//! Model-to-plate placement: read from the slice's own output 3MF, then proven against the
//! sliced model-typed extrusion. Nothing assumes the plate centre or an identity rotation.
use super::gcode::{Gcode, Role};
use super::mesh::{Affine, LayerBuckets, SegmentIndex, Tri, section};
use quick_xml::Reader;
use quick_xml::events::Event;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;

#[derive(Clone, Debug)]
pub struct QidiPlacement {
    /// plate = item o component o translate(-source_offset)
    pub transform: Affine,
    pub item: Affine,
    pub component: Affine,
    pub source_offset: [f64; 3],
    pub source_offset_declared: bool,
    pub face_count: Option<u64>,
    pub source_file: Option<String>,
    pub object_name: Option<String>,
}

fn parse_transform(text: &str) -> Result<Affine, String> {
    let v: Vec<f64> = text
        .split_whitespace()
        .map(|s| s.parse::<f64>().map_err(|e| format!("transform value {s:?}: {e}")))
        .collect::<Result<_, _>>()?;
    if v.len() != 12 || v.iter().any(|x| !x.is_finite()) {
        return Err(format!("3MF transform needs 12 finite numbers, got {text:?}"));
    }
    // 3MF row-vector convention: p' = [x y z 1] * M (4x3). Column form R = M3^T.
    Ok(Affine {
        r: [[v[0], v[3], v[6]], [v[1], v[4], v[7]], [v[2], v[5], v[8]]],
        t: [v[9], v[10], v[11]],
    })
}

fn attr(e: &quick_xml::events::BytesStart<'_>, local: &[u8]) -> Option<String> {
    e.attributes().flatten().find_map(|a| {
        let key = a.key.as_ref();
        let name = key.rsplit(|b| *b == b':').next().unwrap_or(key);
        (name == local)
            .then(|| std::str::from_utf8(&a.value).ok().map(str::to_owned))
            .flatten()
    })
}

fn member(archive: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str) -> Result<String, String> {
    let mut file = archive
        .by_name(name)
        .map_err(|e| format!("slice 3MF member {name}: {e}"))?;
    if file.size() > 16 * 1024 * 1024 {
        return Err(format!("slice 3MF member {name} is larger than 16 MiB"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| format!("slice 3MF member {name}: {e}"))?;
    Ok(text)
}

/// Read the single build item's placement from QIDI Studio's output 3MF.
pub fn read_qidi_3mf(bytes: &[u8]) -> Result<QidiPlacement, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("slice 3MF: {e}"))?;
    let model = member(&mut archive, "3D/3dmodel.model")?;
    let mut reader = Reader::from_str(&model);
    let mut items: Vec<(String, Affine)> = Vec::new();
    // object id -> (components: Vec<(transform)>, has mesh, name)
    let mut objects: BTreeMap<String, (Vec<Affine>, Option<String>)> = BTreeMap::new();
    let mut current: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                b"object" => {
                    let id = attr(&e, b"id").ok_or("3MF object without id")?;
                    objects.entry(id.clone()).or_insert((Vec::new(), attr(&e, b"name")));
                    current = Some(id);
                }
                b"component" => {
                    let owner = current.clone().ok_or("3MF component outside an object")?;
                    let t = match attr(&e, b"transform") {
                        Some(t) => parse_transform(&t)?,
                        None => Affine::IDENTITY,
                    };
                    objects.entry(owner).or_default().0.push(t);
                }
                b"item" => {
                    let id = attr(&e, b"objectid").ok_or("3MF build item without objectid")?;
                    let t = match attr(&e, b"transform") {
                        Some(t) => parse_transform(&t)?,
                        None => Affine::IDENTITY,
                    };
                    items.push((id, t));
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref() == b"object" => current = None,
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("3D/3dmodel.model: {e}")),
            _ => {}
        }
    }
    if items.len() != 1 {
        return Err(format!(
            "slice 3MF has {} build items; feedback maps exactly one sliced object",
            items.len()
        ));
    }
    let (object_id, item) = items.remove(0);
    let (components, object_name) = objects
        .get(&object_id)
        .cloned()
        .ok_or("build item names an unknown object")?;
    if components.len() > 1 {
        return Err(format!(
            "sliced object has {} parts; feedback maps a single-part object",
            components.len()
        ));
    }
    let component = components.first().copied().unwrap_or(Affine::IDENTITY);
    let mut offset = [0.0; 3];
    let mut declared = 0;
    let mut face_count = None;
    let mut source_file = None;
    if let Ok(settings) = member(&mut archive, "Metadata/model_settings.config") {
        let mut reader = Reader::from_str(&settings);
        loop {
            match reader.read_event() {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) if e.local_name().as_ref() == b"metadata" => {
                    if let Some(count) = attr(&e, b"face_count") {
                        face_count = count.parse().ok();
                    }
                    let (Some(key), Some(value)) = (attr(&e, b"key"), attr(&e, b"value")) else {
                        continue;
                    };
                    let axis = match key.as_str() {
                        "source_offset_x" => Some(0),
                        "source_offset_y" => Some(1),
                        "source_offset_z" => Some(2),
                        "source_file" => {
                            source_file = Some(value.clone());
                            None
                        }
                        _ => None,
                    };
                    if let Some(axis) = axis {
                        offset[axis] = value
                            .parse::<f64>()
                            .map_err(|e| format!("source offset {value:?}: {e}"))?;
                        declared += 1;
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => return Err(format!("Metadata/model_settings.config: {e}")),
                _ => {}
            }
        }
    }
    let unoffset = Affine {
        r: Affine::IDENTITY.r,
        t: [-offset[0], -offset[1], -offset[2]],
    };
    Ok(QidiPlacement {
        transform: item.compose(&component).compose(&unoffset),
        item,
        component,
        source_offset: offset,
        source_offset_declared: declared == 3,
        face_count,
        source_file,
        object_name,
    })
}

pub struct ProofPolicy {
    pub proof_layers: usize,
    pub samples_per_layer: usize,
    pub search_mm: f64,
    pub max_p95_mm: f64,
    pub max_median_mm: f64,
    pub max_extent_mm: f64,
    pub bed_z_tolerance_mm: f64,
    pub default_line_width: f64,
}

pub struct Proof {
    pub pass: bool,
    pub report: Value,
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[i.min(sorted.len() - 1)]
}

fn r4(v: f64) -> f64 {
    (v * 1e4).round() / 1e4
}

/// Compare the transformed export mesh with the sliced model-typed extrusion.
pub fn prove(
    tris: &[Tri],
    buckets: &LayerBuckets,
    gcode: &Gcode,
    policy: &ProofPolicy,
) -> Proof {
    let mut failures: Vec<String> = Vec::new();
    // Candidate layers: not the first (elephant-foot compensation), with outer-wall beads.
    let candidates: Vec<usize> = (0..gcode.layers.len())
        .filter(|&l| {
            gcode.layers[l].index > 0
                && gcode.segs[gcode.layers[l].segs.clone()]
                    .iter()
                    .any(|s| s.role == Role::OuterWall)
        })
        .collect();
    let chosen: Vec<usize> = if candidates.len() <= policy.proof_layers {
        candidates.clone()
    } else {
        (0..policy.proof_layers)
            .map(|i| candidates[i * (candidates.len() - 1) / (policy.proof_layers - 1).max(1)])
            .collect()
    };
    let mut residuals: Vec<f64> = Vec::new();
    let mut unmatched = 0usize;
    let mut per_layer = Vec::new();
    for &l in &chosen {
        let layer = &gcode.layers[l];
        let segs = section(tris, buckets.layer(l), layer.z_mid());
        let Some(index) = SegmentIndex::new(&segs, 1.0) else {
            failures.push(format!(
                "layer {} has outer-wall extrusion but the placed mesh has no section at z {:.3}",
                layer.index,
                layer.z_mid()
            ));
            let outer = gcode.segs[layer.segs.clone()]
                .iter()
                .filter(|s| s.role == Role::OuterWall)
                .count();
            unmatched += outer;
            per_layer.push(json!({"layer":layer.index,"z_mm":r4(layer.z_top),"samples":outer,"unmatched":outer}));
            continue;
        };
        let walls: Vec<_> = gcode.segs[layer.segs.clone()]
            .iter()
            .filter(|s| s.role == Role::OuterWall)
            .collect();
        let total: f64 = walls
            .iter()
            .map(|s| ((s.b[0] - s.a[0]) as f64).hypot((s.b[1] - s.a[1]) as f64))
            .sum();
        let step = (total / policy.samples_per_layer as f64).max(0.05);
        let mut layer_res = Vec::new();
        let mut layer_unmatched = 0usize;
        let mut carry = 0.0;
        for s in walls {
            let a = [s.a[0] as f64, s.a[1] as f64];
            let b = [s.b[0] as f64, s.b[1] as f64];
            let len = (b[0] - a[0]).hypot(b[1] - a[1]);
            let half = if s.w > 0.0 {
                s.w as f64 / 2.0
            } else {
                policy.default_line_width / 2.0
            };
            let mut t = carry;
            while t <= len {
                let f = if len > 0.0 { t / len } else { 0.0 };
                let p = [a[0] + f * (b[0] - a[0]), a[1] + f * (b[1] - a[1])];
                match index.nearest(p, policy.search_mm) {
                    Some(d) => layer_res.push((d - half).abs()),
                    None => {
                        layer_unmatched += 1;
                        layer_res.push(policy.search_mm);
                    }
                }
                t += step;
            }
            carry = t - len;
        }
        let mut sorted = layer_res.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        per_layer.push(json!({"layer":layer.index,"z_mm":r4(layer.z_top),"samples":sorted.len(),
            "unmatched":layer_unmatched,"median_mm":r4(quantile(&sorted,0.5)),"p95_mm":r4(quantile(&sorted,0.95))}));
        unmatched += layer_unmatched;
        residuals.extend(layer_res);
    }
    residuals.sort_by(|a, b| a.total_cmp(b));
    let (median, p95, max) = (
        quantile(&residuals, 0.5),
        quantile(&residuals, 0.95),
        residuals.last().copied().unwrap_or(f64::NAN),
    );
    if residuals.is_empty() {
        failures.push("no outer-wall extrusion was available to compare".into());
    } else {
        if !(p95 <= policy.max_p95_mm) {
            failures.push(format!(
                "p95 outer-wall residual {:.3} mm exceeds {:.3} mm",
                p95, policy.max_p95_mm
            ));
        }
        if !(median <= policy.max_median_mm) {
            failures.push(format!(
                "median outer-wall residual {:.3} mm exceeds {:.3} mm",
                median, policy.max_median_mm
            ));
        }
    }
    // Extent: transformed mesh against all model extrusion (bead edges).
    let mut mesh_lo = [f64::INFINITY; 3];
    let mut mesh_hi = [f64::NEG_INFINITY; 3];
    for t in tris {
        for p in t {
            for k in 0..3 {
                mesh_lo[k] = mesh_lo[k].min(p[k]);
                mesh_hi[k] = mesh_hi[k].max(p[k]);
            }
        }
    }
    let mut ext_lo = [f64::INFINITY; 2];
    let mut ext_hi = [f64::NEG_INFINITY; 2];
    let mut top = f64::NEG_INFINITY;
    let mut top_h = 0.0;
    for layer in &gcode.layers {
        let mut any = false;
        for s in &gcode.segs[layer.segs.clone()] {
            if !s.role.is_model() {
                continue;
            }
            any = true;
            let half = if s.w > 0.0 {
                s.w as f64 / 2.0
            } else {
                policy.default_line_width / 2.0
            };
            for p in [s.a, s.b] {
                for k in 0..2 {
                    ext_lo[k] = ext_lo[k].min(p[k] as f64 - half);
                    ext_hi[k] = ext_hi[k].max(p[k] as f64 + half);
                }
            }
        }
        if any && layer.z_top > top {
            top = layer.z_top;
            top_h = layer.height;
        }
    }
    let extent = if gcode.complete && ext_lo[0].is_finite() {
        // Beads outside the placed mesh contradict the placement. The mesh may legitimately
        // reach beyond the beads: the slicer drops walls thinner than it can print.
        let outside = [
            mesh_lo[0] - ext_lo[0],
            mesh_lo[1] - ext_lo[1],
            ext_hi[0] - mesh_hi[0],
            ext_hi[1] - mesh_hi[1],
        ];
        let beyond = [
            ext_lo[0] - mesh_lo[0],
            ext_lo[1] - mesh_lo[1],
            mesh_hi[0] - ext_hi[0],
            mesh_hi[1] - ext_hi[1],
        ];
        let worst = outside.iter().fold(0.0f64, |m, v| m.max(*v));
        let unprinted = beyond.iter().fold(0.0f64, |m, v| m.max(*v));
        if worst > policy.max_extent_mm {
            failures.push(format!(
                "model beads reach {:.3} mm outside the placed mesh (limit {:.3})",
                worst, policy.max_extent_mm
            ));
        }
        let dz = top - mesh_hi[2];
        if !(dz.abs() <= top_h + 1e-3) {
            failures.push(format!(
                "top model layer z {:.3} differs from the placed mesh top {:.3} by more than one layer",
                top, mesh_hi[2]
            ));
        }
        json!({"compared":true,"extrusion_xy_mm":[[r4(ext_lo[0]),r4(ext_lo[1])],[r4(ext_hi[0]),r4(ext_hi[1])]],
            "mesh_xy_mm":[[r4(mesh_lo[0]),r4(mesh_lo[1])],[r4(mesh_hi[0]),r4(mesh_hi[1])]],
            "beads_outside_mesh_mm":r4(worst),"mesh_beyond_beads_mm":r4(unprinted),"top_layer_z_mm":r4(top),"mesh_top_z_mm":r4(mesh_hi[2])})
    } else {
        json!({"compared":false,"reason":"G-code examination incomplete or without model extrusion"})
    };
    if !(mesh_lo[2].abs() <= policy.bed_z_tolerance_mm) {
        failures.push(format!(
            "placed mesh bottom z {:.4} is not on the bed (tolerance {:.4})",
            mesh_lo[2], policy.bed_z_tolerance_mm
        ));
    }
    let pass = failures.is_empty();
    Proof {
        pass,
        report: json!({
            "method":"Outer-wall bead centrelines of the slice against the placed export mesh section at each proof layer's mid plane: residual = |distance to section - bead half width|; plus bead-edge extent, top layer and bed contact.",
            "pass":pass, "failures":failures,
            "proof_layers":chosen.len(), "candidate_layers":candidates.len(),
            "samples":residuals.len(), "unmatched_samples":unmatched,
            "residual_mm":{"median":r4(median),"p95":r4(p95),"max":r4(max)},
            "tolerance_mm":{"median":r4(policy.max_median_mm),"p95":r4(policy.max_p95_mm),
                "extent":r4(policy.max_extent_mm),"bed_z":policy.bed_z_tolerance_mm,"search":policy.search_mm},
            "extent":extent, "mesh_bottom_z_mm":r4(mesh_lo[2]),
            "layers":per_layer,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_vector_transform_becomes_column_form() {
        // QIDI's B build item: rotation ~63.8 degrees and a plate translation.
        let t = parse_transform(
            "0.441676049 -0.897174603 0 0.897174603 0.441676049 0 0 0 1 135.4253 136.26324 -0.299999624",
        )
        .unwrap();
        // +X maps to (0.4417, -0.8972): the first matrix row is the image of +X.
        let x = t.linear([1.0, 0.0, 0.0]);
        assert!((x[0] - 0.441676049).abs() < 1e-12 && (x[1] + 0.897174603).abs() < 1e-12);
        assert!((t.z_rotation_deg() + 63.79).abs() < 0.01);
        assert_eq!(t.apply([0.0; 3]), [135.4253, 136.26324, -0.299999624]);
        assert!(parse_transform("1 0 0").is_err());
    }
}
