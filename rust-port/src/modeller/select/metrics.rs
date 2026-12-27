//! Compact metrics of an exact face set: world area and bounds, per-object counts, and,
//! under an explicit connectivity policy, components and boundary edges of the selection.
//! Membership itself is never copied into the metrics.
use super::graph::{Connectivity, Slot};
use super::{
    Ctx, FaceRef, FaceSet, ObjectSummary, apply, budget_error, cross, invalid, norm, sub,
    try_filled,
};
use crate::modeller::mesh::ModelResult;

fn finite_metric(value: f64, field: &str, face: FaceRef) -> ModelResult<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid(
            field,
            format!(
                "Nonfinite {field} at face {}/{}/{}; finite source coordinates overflow metric arithmetic.",
                face.object, face.mesh, face.face
            ),
        ))
    }
}

pub(super) struct Metrics {
    pub area_mm2: f64,
    pub bounds_mm: Option<[[f64; 3]; 2]>,
    pub objects: u64,
    pub per_object: Vec<ObjectSummary>,
    pub per_object_truncated: bool,
    pub components: Option<u64>,
    pub boundary_edges: Option<u64>,
    pub boundary_length_mm: Option<f64>,
    pub unchecked: Option<String>,
}

pub(super) fn measure(
    ctx: &mut Ctx<'_>,
    set: &FaceSet,
    policy: Connectivity,
) -> ModelResult<Metrics> {
    let asset = ctx.asset;
    let mut m = Metrics {
        area_mm2: 0.0,
        bounds_mm: None,
        objects: 0,
        per_object: Vec::new(),
        per_object_truncated: false,
        components: Some(0),
        boundary_edges: Some(0),
        boundary_length_mm: Some(0.0),
        unchecked: None,
    };
    let faces = set.faces();
    let mut start = 0;
    while start < faces.len() {
        let object_index = faces[start].object;
        let mut end = start;
        while end < faces.len() && faces[end].object == object_index {
            end += 1;
        }
        let group = &faces[start..end];
        start = end;
        let object = &asset.objects[object_index];
        let mesh = &asset.meshes[object.mesh];
        let world = |f: usize| {
            mesh.triangles[f].map(|v| apply(&object.transform, mesh.positions[v as usize]))
        };
        let mut area = 0.0;
        for r in group {
            ctx.budget.step(1)?;
            let p = world(r.face);
            if p.iter().flatten().any(|value| !value.is_finite()) {
                return Err(invalid(
                    "metrics.bounds_mm",
                    format!(
                        "Nonfinite world position at face {}/{}/{}; cannot report bounds or area.",
                        r.object, r.mesh, r.face
                    ),
                ));
            }
            let face_area = finite_metric(
                0.5 * norm(cross(sub(p[1], p[0]), sub(p[2], p[0]))),
                "metrics.area_mm2",
                *r,
            )?;
            area = finite_metric(area + face_area, "metrics.area_mm2", *r)?;
            for q in p {
                let b = m.bounds_mm.get_or_insert([q, q]);
                for k in 0..3 {
                    b[0][k] = b[0][k].min(q[k]);
                    b[1][k] = b[1][k].max(q[k]);
                }
            }
        }
        m.area_mm2 = finite_metric(m.area_mm2 + area, "metrics.area_mm2", group[0])?;
        m.objects += 1;
        if m.per_object.len() < ctx.limits.max_object_summaries {
            m.per_object.push(ObjectSummary {
                object: object_index,
                mesh: object.mesh,
                faces: group.len() as u64,
                area_mm2: area,
            });
        } else {
            m.per_object_truncated = true;
        }
        if m.unchecked.is_some() {
            continue;
        }
        // Topology metrics: a budget stop leaves them explicitly unchecked, never zero.
        let topology = (|| -> ModelResult<(u64, u64, f64)> {
            let graph = ctx.graph(object.mesh, policy)?;
            let n = mesh.triangles.len();
            ctx.budget
                .charge((n as u64).saturating_mul(2), "max_bytes")?;
            let mut selected = try_filled(n, false)?;
            for r in group {
                selected[r.face] = true;
            }
            let mut visited = try_filled(n, false)?;
            let (mut components, mut boundary, mut length) = (0_u64, 0_u64, 0.0);
            // Every selected face is marked before pushing, so the traversal stack
            // needs at most one slot per member of this object group.
            ctx.budget.charge(
                (group.len() as u64).saturating_mul(std::mem::size_of::<u32>() as u64),
                "max_bytes",
            )?;
            let mut stack: Vec<u32> = Vec::new();
            stack
                .try_reserve_exact(group.len())
                .map_err(|_| budget_error("allocation"))?;
            for r in group {
                if visited[r.face] {
                    continue;
                }
                components += 1;
                visited[r.face] = true;
                stack.push(r.face as u32);
                while let Some(f) = stack.pop() {
                    for slot in graph.slots[f as usize] {
                        ctx.budget.step(1)?;
                        if let Slot::Shared(g) = slot {
                            if selected[g as usize] && !visited[g as usize] {
                                visited[g as usize] = true;
                                stack.push(g);
                            }
                        }
                    }
                }
            }
            for r in group {
                let p = world(r.face);
                for (k, slot) in graph.slots[r.face].iter().enumerate() {
                    match slot {
                        Slot::Shared(g) if selected[*g as usize] => {}
                        Slot::Degenerate => {}
                        _ => {
                            boundary += 1;
                            let edge_length = finite_metric(
                                norm(sub(p[(k + 1) % 3], p[k])),
                                "metrics.boundary_length_mm",
                                *r,
                            )?;
                            length = finite_metric(
                                length + edge_length,
                                "metrics.boundary_length_mm",
                                *r,
                            )?;
                        }
                    }
                }
            }
            Ok((components, boundary, length))
        })();
        match topology {
            Ok((c, b, l)) => {
                m.components = m.components.map(|v| v + c);
                m.boundary_edges = m.boundary_edges.map(|v| v + b);
                if let Some(previous) = m.boundary_length_mm {
                    m.boundary_length_mm = Some(finite_metric(
                        previous + l,
                        "metrics.boundary_length_mm",
                        group[0],
                    )?);
                }
            }
            Err(error) if error.code == "selection_budget_exceeded" => {
                m.unchecked = Some(format!("{}: {}", error.code, error.message));
                m.components = None;
                m.boundary_edges = None;
                m.boundary_length_mm = None;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::super::{Query, SelectOptions, select};
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};

    fn triangle(positions: [[f64; 3]; 3]) -> ModelAsset {
        ModelAsset {
            meshes: vec![Mesh {
                id: "analytic-triangle".into(),
                positions: positions.to_vec(),
                triangles: vec![[0, 1, 2]],
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None],
            }],
            objects: vec![ModelObject {
                id: "one".into(),
                name: "one".into(),
                mesh: 0,
                transform: IDENTITY,
            }],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    #[test]
    fn component_stack_is_admitted_before_topology_metrics() {
        let asset = triangle([[0., 0., 0.], [3., 0., 0.], [0., 4., 0.]]);
        let mut options = SelectOptions::default();
        // One membership tuple (24), the graph estimate (256), and two flags (2).
        // Four more bytes are required for the one-face traversal stack.
        options.limits.max_bytes = 282;
        let stopped = select(&asset, &Query::All, &options).unwrap();
        assert_eq!(stopped.report.faces, 1);
        assert_eq!(stopped.report.area_mm2, 6.0);
        assert_eq!(stopped.report.components, None);
        assert!(stopped.report.metrics_unchecked.is_some());
        assert_eq!(stopped.report.charged_bytes, 282);
        options.limits.max_bytes = 286;
        let complete = select(&asset, &Query::All, &options).unwrap();
        assert_eq!(complete.report.components, Some(1));
        assert_eq!(complete.report.boundary_edges, Some(3));
        assert_eq!(complete.report.boundary_length_mm, Some(12.0));
        assert_eq!(complete.report.charged_bytes, 286);
        assert!(complete.report.metrics_unchecked.is_none());
    }

    #[test]
    fn finite_large_triangles_refuse_nonfinite_metrics_with_face_location() {
        let ordinary = select(
            &triangle([[0., 0., 0.], [3., 0., 0.], [0., 4., 0.]]),
            &Query::All,
            &SelectOptions::default(),
        )
        .unwrap();
        assert_eq!(ordinary.report.area_mm2, 6.0);
        assert_eq!(ordinary.report.boundary_length_mm, Some(12.0));

        let area = select(
            &triangle([[0., 0., 0.], [1e200, 0., 0.], [0., 1e200, 0.]]),
            &Query::All,
            &SelectOptions::default(),
        )
        .unwrap_err();
        assert_eq!(area.code, "selection_invalid");
        assert_eq!(area.field.as_deref(), Some("metrics.area_mm2"));
        assert!(area.message.contains("face 0/0/0"), "{}", area.message);

        // The cross product is 1, so area is 1/2; squaring the 1e200 edge
        // overflows the ordinary norm used for boundary length.
        let boundary = select(
            &triangle([[0., 0., 0.], [1e200, 0., 0.], [1e200, 1e-200, 0.]]),
            &Query::All,
            &SelectOptions::default(),
        )
        .unwrap_err();
        assert_eq!(boundary.code, "selection_invalid");
        assert_eq!(
            boundary.field.as_deref(),
            Some("metrics.boundary_length_mm")
        );
        assert!(
            boundary.message.contains("face 0/0/0"),
            "{}",
            boundary.message
        );
    }
}
