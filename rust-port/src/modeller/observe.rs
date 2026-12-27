//! Compact numerical observation of a `ModelAsset`: world bounds and dimensions,
//! inventory, per-object metrics and bounded exact-position edge topology.
//!
//! Object transforms map canonical mesh-local to canonical world and already carry
//! any import height normalization (`import::load_source` pre-multiplies it), so each
//! object transform is applied exactly once; `normalization` and `source_to_mm_z_up`
//! are reported, never reapplied. Nothing here repairs geometry or issues a validity
//! or printability verdict. Large arrays are never returned; lists are paginated.
use std::collections::HashMap;
use std::ops::Range;

use serde_json::{Map, Value, json};

use super::mesh::{Matrix4, Mesh, ModelAsset, ModelError, ModelResult};

pub const SUMMARY_FORMAT: &str = "3dp.modeller.observe.summary/1";
/// Hard ceiling on any returned list page, whatever the caller asks for.
pub const MAX_PAGE: usize = 1000;
/// Vertex (and, for summaries, triangle) transforms spent on exact world geometry.
pub const DEFAULT_MAX_TRANSFORMED_ELEMENTS: u64 = 64_000_000;
pub const DEFAULT_MAX_TOPOLOGY_TRIANGLES_PER_MESH: usize = 100_000;
pub const DEFAULT_MAX_TOPOLOGY_TRIANGLES_TOTAL: usize = 200_000;

type Aabb = ([f64; 3], [f64; 3]);
type Linear = [[f64; 3]; 3];

#[derive(Debug, Clone)]
pub struct ObserveOptions {
    pub object_offset: usize,
    pub object_limit: usize,
    pub mesh_offset: usize,
    pub mesh_limit: usize,
    /// Cap for materials, textures, diagnostics, per-mesh material rows and largest components.
    pub list_limit: usize,
    pub max_transformed_elements: u64,
    pub max_topology_triangles_per_mesh: usize,
    pub max_topology_triangles_total: usize,
}

impl Default for ObserveOptions {
    fn default() -> Self {
        Self {
            object_offset: 0,
            object_limit: 32,
            mesh_offset: 0,
            mesh_limit: 32,
            list_limit: 16,
            max_transformed_elements: DEFAULT_MAX_TRANSFORMED_ELEMENTS,
            // Default summaries stay light on million-face imports; larger meshes report
            // topology as unchecked. Callers opt in through summary_with; FM04 owns assurance.
            max_topology_triangles_per_mesh: DEFAULT_MAX_TOPOLOGY_TRIANGLES_PER_MESH,
            max_topology_triangles_total: DEFAULT_MAX_TOPOLOGY_TRIANGLES_TOTAL,
        }
    }
}

/// Exact world-space axis-aligned bounds of all placed triangles, in millimetres.
pub fn bounds(asset: &ModelAsset) -> ModelResult<([f64; 3], [f64; 3])> {
    bounds_with_budget(asset, DEFAULT_MAX_TRANSFORMED_ELEMENTS)
}

/// As [`bounds`], refusing rather than approximating when the exact computation
/// would exceed `max_transformed_elements` vertex transforms.
pub fn bounds_with_budget(
    asset: &ModelAsset,
    max_transformed_elements: u64,
) -> ModelResult<([f64; 3], [f64; 3])> {
    validate(asset)?;
    let locals = mesh_locals(asset)?;
    match place_objects(asset, &locals, false, max_transformed_elements)? {
        Placed::OverBudget { needed } => Err(budget_error(needed, max_transformed_elements)),
        Placed::Exact { objects, .. } => {
            union(objects.iter().flatten().map(|o| o.bounds)).ok_or_else(no_geometry_error)
        }
    }
}

pub fn summary(asset: &ModelAsset) -> ModelResult<Value> {
    summary_with(asset, &ObserveOptions::default())
}

pub fn summary_with(asset: &ModelAsset, options: &ObserveOptions) -> ModelResult<Value> {
    validate(asset)?;
    let locals = mesh_locals(asset)?;

    let mut instances = vec![0u64; asset.meshes.len()];
    for o in &asset.objects {
        instances[o.mesh] += 1;
    }
    let placed_triangles: u64 = asset
        .objects
        .iter()
        .map(|o| asset.meshes[o.mesh].triangles.len() as u64)
        .sum();
    let stored_vertices: u64 = asset.meshes.iter().map(|m| m.positions.len() as u64).sum();
    let stored_triangles: u64 = asset.meshes.iter().map(|m| m.triangles.len() as u64).sum();

    let (exact, work) = match place_objects(asset, &locals, true, options.max_transformed_elements)?
    {
        Placed::Exact { objects, cost } => (
            Some(objects),
            json!({
                "transformed_elements": cost,
                "budget": options.max_transformed_elements,
            }),
        ),
        Placed::OverBudget { needed } => (
            None,
            json!({
                "transformed_elements": 0,
                "needed": needed,
                "budget": options.max_transformed_elements,
            }),
        ),
    };
    let world = exact
        .as_ref()
        .and_then(|objs| union(objs.iter().flatten().map(|o| o.bounds)));
    let enclosing = match exact {
        Some(_) => None,
        None => Some(enclosing_bounds(asset, &locals)?),
    };
    let status = match (&exact, &world) {
        (None, _) => "budget_exceeded",
        (Some(_), None) => "no_placed_geometry",
        (Some(_), Some(_)) => "exact",
    };
    let placed_area = match &exact {
        Some(objs) => {
            let s = objs
                .iter()
                .flatten()
                .filter_map(|o| o.area)
                .fold(0.0, |s, a| s + a);
            if !s.is_finite() {
                return Err(derived_error("placed surface area", "objects".into()));
            }
            json!(s)
        }
        None => Value::Null,
    };
    let enclosing_union = enclosing
        .as_ref()
        .and_then(|e| union(e.iter().flatten().copied()))
        .map(enclosing_json)
        .unwrap_or(Value::Null);
    let objects_without_geometry = asset
        .objects
        .iter()
        .filter(|o| locals[o.mesh].bounds.is_none())
        .count();

    let (mesh_range, mut mesh_page) =
        page(asset.meshes.len(), options.mesh_offset, options.mesh_limit);
    let (object_range, mut object_page) = page(
        asset.objects.len(),
        options.object_offset,
        options.object_limit,
    );

    // Topology only for meshes this page actually shows, under per-mesh and total caps.
    let mut topo: HashMap<usize, TopologyResult> = HashMap::new();
    let mut topo_left = options.max_topology_triangles_total;
    let wanted = mesh_range
        .clone()
        .chain(object_range.clone().map(|oi| asset.objects[oi].mesh));
    for mi in wanted {
        if topo.contains_key(&mi) {
            continue;
        }
        let t = asset.meshes[mi].triangles.len();
        let result = if t > options.max_topology_triangles_per_mesh || t > u32::MAX as usize {
            TopologyResult::Skipped {
                reason: "per_mesh_budget",
                triangles: t,
                budget: options.max_topology_triangles_per_mesh,
            }
        } else if t > topo_left {
            TopologyResult::Skipped {
                reason: "total_budget",
                triangles: t,
                budget: topo_left,
            }
        } else {
            topo_left -= t;
            TopologyResult::Analysed(topology(&asset.meshes[mi], options.list_limit))
        };
        topo.insert(mi, result);
    }

    let object_items: Vec<Value> = object_range
        .map(|oi| {
            let o = &asset.objects[oi];
            let world = exact.as_ref().and_then(|objs| objs[oi].as_ref());
            let enclosing = enclosing.as_ref().and_then(|e| e[oi]);
            object_item(oi, asset, &locals, world, enclosing, topo.get(&o.mesh))
        })
        .collect();
    object_page.insert("items".into(), Value::Array(object_items));

    let mesh_items: Vec<Value> = mesh_range
        .map(|mi| {
            mesh_item(
                mi,
                asset,
                &locals[mi],
                instances[mi],
                &topo[&mi],
                options.list_limit,
            )
        })
        .collect();
    mesh_page.insert("items".into(), Value::Array(mesh_items));

    let mut stored_faces = vec![0u64; asset.materials.len()];
    let mut placed_faces = vec![0u64; asset.materials.len()];
    let (mut unassigned_stored, mut unassigned_placed) = (0u64, 0u64);
    for (mi, local) in locals.iter().enumerate() {
        for &(m, n) in &local.material_faces {
            stored_faces[m as usize] += n;
            placed_faces[m as usize] += n * instances[mi];
        }
        unassigned_stored += local.unassigned_faces;
        unassigned_placed += local.unassigned_faces * instances[mi];
    }
    let (range, mut materials) = page(asset.materials.len(), 0, options.list_limit);
    let items: Vec<Value> = range
        .map(|i| {
            json!({
                "index": i,
                "name": asset.materials[i].name,
                "stored_faces": stored_faces[i],
                "placed_faces": placed_faces[i],
            })
        })
        .collect();
    materials.insert("items".into(), Value::Array(items));
    materials.insert("unassigned_stored_faces".into(), json!(unassigned_stored));
    materials.insert("unassigned_placed_faces".into(), json!(unassigned_placed));

    let (range, mut textures) = page(asset.textures.len(), 0, options.list_limit);
    let items: Vec<Value> = range
        .map(|i| {
            let t = &asset.textures[i];
            json!({"index": i, "name": t.name, "mime_type": t.mime_type, "bytes": t.bytes.len()})
        })
        .collect();
    textures.insert("items".into(), Value::Array(items));

    let (range, mut diagnostics) = page(asset.diagnostics.len(), 0, options.list_limit);
    let items: Vec<Value> = range
        .map(|i| {
            let d = &asset.diagnostics[i];
            json!({"code": d.code, "message": d.message})
        })
        .collect();
    diagnostics.insert("items".into(), Value::Array(items));

    Ok(json!({
        "format": SUMMARY_FORMAT,
        "units": "mm",
        "frame": "canonical_z_up",
        "counts": {
            "meshes": asset.meshes.len(),
            "objects": asset.objects.len(),
            "materials": asset.materials.len(),
            "textures": asset.textures.len(),
            "import_diagnostics": asset.diagnostics.len(),
            "stored_vertices": stored_vertices,
            "stored_triangles": stored_triangles,
            "placed_triangles": placed_triangles,
            "objects_without_placed_geometry": objects_without_geometry,
        },
        "world_bounds_status": status,
        "world_bounds": world.map(bounds_json).unwrap_or(Value::Null),
        "enclosing_bounds": enclosing_union,
        "placed_surface_area_mm2": placed_area,
        "work": work,
        "normalization": {
            "matrix": asset.normalization,
            "uniform_scale": uniform_scale(&asset.normalization),
            "reapplied_by_observe": false,
        },
        "source_to_mm_z_up": asset.source_to_mm_z_up,
        "objects": Value::Object(object_page),
        "meshes": Value::Object(mesh_page),
        "materials": Value::Object(materials),
        "textures": Value::Object(textures),
        "import_diagnostics": Value::Object(diagnostics),
        "conventions": [
            "World coordinates are object.transform applied once to mesh-local positions; object transforms already include any import normalization.",
            "Bounds cover vertices referenced by triangles; unreferenced stored vertices never contribute dimensions.",
            "Topology is per mesh, in mesh-local space, joining edges only where corner positions are bitwise equal; no tolerance weld or repair.",
        ],
        "not_established": [
            "self-intersection",
            "coincident or overlapping faces",
            "wall thickness",
            "printability",
            "visual correctness",
        ],
    }))
}

// ---------------------------------------------------------------- validation

fn refuse(code: &str, message: String, field: String, hint: &str) -> ModelError {
    let mut e = ModelError::new(code, message, 2);
    e.field = Some(field);
    e.hint = hint.into();
    e
}

fn check_matrix(m: &Matrix4, field: String) -> ModelResult<()> {
    if !m.iter().flatten().all(|v| v.is_finite()) {
        return Err(refuse(
            "nonfinite_transform",
            format!("{field} contains a non-finite entry: {m:?}"),
            field,
            "Correct the transform; observation does not substitute a value.",
        ));
    }
    if m[3] != [0.0, 0.0, 0.0, 1.0] {
        return Err(refuse(
            "non_affine_transform",
            format!("{field} bottom row is {:?}, expected [0, 0, 0, 1]", m[3]),
            field,
            "Object and conversion transforms must be affine (row-major, column vectors).",
        ));
    }
    Ok(())
}

fn validate(asset: &ModelAsset) -> ModelResult<()> {
    check_matrix(&asset.source_to_mm_z_up, "source_to_mm_z_up".into())?;
    check_matrix(&asset.normalization, "normalization".into())?;
    let hint = "Re-import the source; the stored document is inconsistent.";
    for (mi, mesh) in asset.meshes.iter().enumerate() {
        for (vi, p) in mesh.positions.iter().enumerate() {
            if !p.iter().all(|c| c.is_finite()) {
                return Err(refuse(
                    "nonfinite_position",
                    format!("mesh {:?} vertex {vi} is not finite: {p:?}", mesh.id),
                    format!("meshes[{mi}].positions[{vi}]"),
                    hint,
                ));
            }
        }
        let n = mesh.positions.len();
        for (ti, t) in mesh.triangles.iter().enumerate() {
            if let Some(bad) = t.iter().find(|&&i| i as usize >= n) {
                return Err(refuse(
                    "triangle_index_out_of_range",
                    format!(
                        "mesh {:?} triangle {ti} references vertex {bad} of {n}",
                        mesh.id
                    ),
                    format!("meshes[{mi}].triangles[{ti}]"),
                    hint,
                ));
            }
        }
        let faces = mesh.triangles.len();
        if mesh.face_materials.len() != faces {
            return Err(refuse(
                "face_material_count_mismatch",
                format!(
                    "mesh {:?} has {} face material entries for {faces} triangles",
                    mesh.id,
                    mesh.face_materials.len()
                ),
                format!("meshes[{mi}].face_materials"),
                hint,
            ));
        }
        for (fi, m) in mesh.face_materials.iter().enumerate() {
            if let Some(m) = m
                && *m as usize >= asset.materials.len()
            {
                return Err(refuse(
                    "material_index_out_of_range",
                    format!(
                        "mesh {:?} face {fi} references material {m} of {}",
                        mesh.id,
                        asset.materials.len()
                    ),
                    format!("meshes[{mi}].face_materials[{fi}]"),
                    hint,
                ));
            }
        }
        let corners = [
            ("corner_normals", mesh.corner_normals.as_ref().map(Vec::len)),
            ("corner_uv0", mesh.corner_uv0.as_ref().map(Vec::len)),
            ("corner_colours", mesh.corner_colours.as_ref().map(Vec::len)),
        ];
        for (name, len) in corners {
            if let Some(len) = len
                && len != 3 * faces
            {
                return Err(refuse(
                    "corner_attribute_count_mismatch",
                    format!(
                        "mesh {:?} {name} has {len} entries for {} corners",
                        mesh.id,
                        3 * faces
                    ),
                    format!("meshes[{mi}].{name}"),
                    hint,
                ));
            }
        }
    }
    for (oi, o) in asset.objects.iter().enumerate() {
        if o.mesh >= asset.meshes.len() {
            return Err(refuse(
                "mesh_index_out_of_range",
                format!(
                    "object {:?} references mesh {} of {}",
                    o.id,
                    o.mesh,
                    asset.meshes.len()
                ),
                format!("objects[{oi}].mesh"),
                hint,
            ));
        }
        check_matrix(&o.transform, format!("objects[{oi}].transform"))?;
    }
    Ok(())
}

fn budget_error(needed: u64, budget: u64) -> ModelError {
    refuse(
        "observation_budget_exceeded",
        format!("exact world bounds need {needed} vertex transforms; budget is {budget}"),
        "max_transformed_elements".into(),
        "Raise the observation budget or observe fewer objects; conservative enclosing bounds are available from the summary.",
    )
}

fn no_geometry_error() -> ModelError {
    refuse(
        "no_placed_geometry",
        "no object places a mesh with triangles, so the asset has no dimensions".into(),
        "objects".into(),
        "Import or place geometry before measuring it.",
    )
}

fn derived_error(what: &str, field: String) -> ModelError {
    refuse(
        "nonfinite_derived_metric",
        format!("{what} overflows f64 for {field}"),
        field,
        "Check the declared units and transform scale.",
    )
}

// ---------------------------------------------------------------- vector helpers

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn linear(m: &Matrix4) -> Linear {
    [
        [m[0][0], m[0][1], m[0][2]],
        [m[1][0], m[1][1], m[1][2]],
        [m[2][0], m[2][1], m[2][2]],
    ]
}

fn translation(m: &Matrix4) -> [f64; 3] {
    [m[0][3], m[1][3], m[2][3]]
}

/// Same left-to-right order as `m·p + t`, so adding `t` afterwards is bit-identical.
fn apply(l: &Linear, p: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|k| l[k][0] * p[0] + l[k][1] * p[1] + l[k][2] * p[2])
}

fn determinant(l: &Linear) -> f64 {
    l[0][0] * (l[1][1] * l[2][2] - l[1][2] * l[2][1])
        - l[0][1] * (l[1][0] * l[2][2] - l[1][2] * l[2][0])
        + l[0][2] * (l[1][0] * l[2][1] - l[1][1] * l[2][0])
}

/// Cofactor matrix: (L a) × (L b) = cof(L) (a × b).
fn cofactor(l: &Linear) -> Linear {
    [
        [
            l[1][1] * l[2][2] - l[1][2] * l[2][1],
            l[1][2] * l[2][0] - l[1][0] * l[2][2],
            l[1][0] * l[2][1] - l[1][1] * l[2][0],
        ],
        [
            l[0][2] * l[2][1] - l[0][1] * l[2][2],
            l[0][0] * l[2][2] - l[0][2] * l[2][0],
            l[0][1] * l[2][0] - l[0][0] * l[2][1],
        ],
        [
            l[0][1] * l[1][2] - l[0][2] * l[1][1],
            l[0][2] * l[1][0] - l[0][0] * l[1][2],
            l[0][0] * l[1][1] - l[0][1] * l[1][0],
        ],
    ]
}

fn extend(b: &mut Option<Aabb>, p: [f64; 3]) {
    match b {
        None => *b = Some((p, p)),
        Some((lo, hi)) => {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
}

fn union(boxes: impl Iterator<Item = Aabb>) -> Option<Aabb> {
    let mut u = None;
    for (lo, hi) in boxes {
        extend(&mut u, lo);
        extend(&mut u, hi);
    }
    u
}

fn bounds_json((lo, hi): Aabb) -> Value {
    json!({"min": lo, "max": hi, "dimensions": sub(hi, lo)})
}

fn enclosing_json(b: Aabb) -> Value {
    let mut v = bounds_json(b);
    v["method"] = json!("transformed_local_aabb");
    v["exact"] = json!(false);
    v
}

fn uniform_scale(m: &Matrix4) -> Value {
    let s = m[0][0];
    let l = linear(m);
    let diagonal = (0..3).all(|r| {
        (0..3).all(|c| {
            let want = if r == c { s } else { 0.0 };
            l[r][c] == want
        })
    });
    if diagonal && translation(m) == [0.0; 3] {
        json!(s)
    } else {
        Value::Null
    }
}

fn page(total: usize, offset: usize, limit: usize) -> (Range<usize>, Map<String, Value>) {
    let limit = limit.min(MAX_PAGE);
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let mut m = Map::new();
    m.insert("total".into(), json!(total));
    m.insert("offset".into(), json!(offset));
    m.insert("limit".into(), json!(limit));
    m.insert("returned".into(), json!(end - start));
    m.insert("truncated".into(), json!(end - start < total));
    m.insert(
        "next_offset".into(),
        if end < total { json!(end) } else { Value::Null },
    );
    (start..end, m)
}

// ---------------------------------------------------------------- mesh-local metrics

struct MeshLocal {
    referenced: Vec<bool>,
    referenced_count: usize,
    bounds: Option<Aabb>,
    area: f64,
    signed_volume: f64,
    index_degenerate: usize,
    zero_area: usize,
    unassigned_faces: u64,
    material_faces: Vec<(u32, u64)>,
}

fn mesh_locals(asset: &ModelAsset) -> ModelResult<Vec<MeshLocal>> {
    asset
        .meshes
        .iter()
        .enumerate()
        .map(|(mi, m)| mesh_local(mi, m))
        .collect()
}

fn mesh_local(mi: usize, mesh: &Mesh) -> ModelResult<MeshLocal> {
    let mut referenced = vec![false; mesh.positions.len()];
    let (mut area, mut signed_volume) = (0.0f64, 0.0f64);
    let (mut index_degenerate, mut zero_area) = (0, 0);
    for t in &mesh.triangles {
        let [a, b, c] = t.map(|i| mesh.positions[i as usize]);
        for &i in t {
            referenced[i as usize] = true;
        }
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] {
            index_degenerate += 1;
        }
        let n = cross(sub(b, a), sub(c, a));
        if n == [0.0; 3] {
            zero_area += 1;
        }
        area += 0.5 * norm(n);
        signed_volume += dot(a, cross(b, c)) / 6.0;
    }
    if !area.is_finite() || !signed_volume.is_finite() {
        return Err(derived_error(
            "local area or volume",
            format!("meshes[{mi}]"),
        ));
    }
    let mut bounds = None;
    let mut referenced_count = 0;
    for (p, &r) in mesh.positions.iter().zip(&referenced) {
        if r {
            referenced_count += 1;
            extend(&mut bounds, *p);
        }
    }
    let mut histogram: HashMap<u32, u64> = HashMap::new();
    let mut unassigned_faces = 0;
    for m in &mesh.face_materials {
        match m {
            Some(m) => *histogram.entry(*m).or_default() += 1,
            None => unassigned_faces += 1,
        }
    }
    let mut material_faces: Vec<(u32, u64)> = histogram.into_iter().collect();
    material_faces.sort_unstable();
    Ok(MeshLocal {
        referenced,
        referenced_count,
        bounds,
        area,
        signed_volume,
        index_degenerate,
        zero_area,
        unassigned_faces,
        material_faces,
    })
}

// ---------------------------------------------------------------- world placement

struct ObjectWorld {
    bounds: Aabb,
    area: Option<f64>,
}

enum Placed {
    Exact {
        objects: Vec<Option<ObjectWorld>>,
        cost: u64,
    },
    OverBudget {
        needed: u64,
    },
}

/// Placement of one mesh under one linear part, before translation.
struct Relative {
    bounds: Aabb,
    area: Option<f64>,
}

fn place_objects(
    asset: &ModelAsset,
    locals: &[MeshLocal],
    with_area: bool,
    budget: u64,
) -> ModelResult<Placed> {
    // Objects sharing a mesh and an exactly equal linear part differ only by translation.
    let mut keys: HashMap<(usize, [u64; 9]), usize> = HashMap::new();
    let mut groups: Vec<(usize, Linear, usize)> = Vec::new();
    let mut group_of = Vec::with_capacity(asset.objects.len());
    let mut needed = 0u64;
    for (oi, o) in asset.objects.iter().enumerate() {
        let l = linear(&o.transform);
        let mut bits = [0u64; 9];
        for (b, v) in bits.iter_mut().zip(l.iter().flatten()) {
            *b = v.to_bits();
        }
        let key = (o.mesh, bits);
        let g = *keys.entry(key).or_insert_with(|| {
            let local = &locals[o.mesh];
            let area_cost = if with_area {
                asset.meshes[o.mesh].triangles.len() as u64
            } else {
                0
            };
            needed = needed.saturating_add(local.referenced_count as u64 + area_cost);
            groups.push((o.mesh, l, oi));
            groups.len() - 1
        });
        group_of.push(g);
    }
    if needed > budget {
        return Ok(Placed::OverBudget { needed });
    }
    let mut relative = Vec::with_capacity(groups.len());
    for (mi, l, first) in &groups {
        let r = place_linear(&asset.meshes[*mi], &locals[*mi], l, with_area)
            .map_err(|()| nonfinite_world(*first))?;
        relative.push(r);
    }
    let mut objects = Vec::with_capacity(asset.objects.len());
    for (oi, (o, &g)) in asset.objects.iter().zip(&group_of).enumerate() {
        let Some(r) = &relative[g] else {
            objects.push(None);
            continue;
        };
        let t = translation(&o.transform);
        let lo = [0, 1, 2].map(|k| r.bounds.0[k] + t[k]);
        let hi = [0, 1, 2].map(|k| r.bounds.1[k] + t[k]);
        if !lo.iter().chain(&hi).all(|c| c.is_finite()) {
            return Err(nonfinite_world(oi));
        }
        objects.push(Some(ObjectWorld {
            bounds: (lo, hi),
            area: r.area,
        }));
    }
    Ok(Placed::Exact {
        objects,
        cost: needed,
    })
}

fn place_linear(
    mesh: &Mesh,
    local: &MeshLocal,
    l: &Linear,
    with_area: bool,
) -> Result<Option<Relative>, ()> {
    let mut b = None;
    for (p, &r) in mesh.positions.iter().zip(&local.referenced) {
        if r {
            let w = apply(l, *p);
            if !w.iter().all(|c| c.is_finite()) {
                return Err(());
            }
            extend(&mut b, w);
        }
    }
    let Some(bounds) = b else { return Ok(None) };
    let area = if with_area {
        let c = cofactor(l);
        let mut s = 0.0f64;
        for t in &mesh.triangles {
            let [p0, p1, p2] = t.map(|i| mesh.positions[i as usize]);
            s += 0.5 * norm(apply(&c, cross(sub(p1, p0), sub(p2, p0))));
        }
        if !s.is_finite() {
            return Err(());
        }
        Some(s)
    } else {
        None
    };
    Ok(Some(Relative { bounds, area }))
}

fn nonfinite_world(oi: usize) -> ModelError {
    refuse(
        "nonfinite_world_coordinate",
        format!("object {oi} maps finite local geometry outside the f64 range"),
        format!("objects[{oi}].transform"),
        "Correct the transform or the declared source units.",
    )
}

/// Conservative per-object bounds from transformed local-AABB corners, used only
/// when exact placement exceeds its budget. Exact only for axis-permuting transforms.
fn enclosing_bounds(asset: &ModelAsset, locals: &[MeshLocal]) -> ModelResult<Vec<Option<Aabb>>> {
    let mut out = Vec::with_capacity(asset.objects.len());
    for (oi, o) in asset.objects.iter().enumerate() {
        let Some((lo, hi)) = locals[o.mesh].bounds else {
            out.push(None);
            continue;
        };
        let (l, t) = (linear(&o.transform), translation(&o.transform));
        let mut b = None;
        for corner in 0..8 {
            let p = [0, 1, 2].map(|k| if corner >> k & 1 == 1 { hi[k] } else { lo[k] });
            let w = apply(&l, p);
            let w = [0, 1, 2].map(|k| w[k] + t[k]);
            if !w.iter().all(|c| c.is_finite()) {
                return Err(nonfinite_world(oi));
            }
            extend(&mut b, w);
        }
        out.push(b);
    }
    Ok(out)
}

// ---------------------------------------------------------------- topology

enum TopologyResult {
    Analysed(Topology),
    Skipped {
        reason: &'static str,
        triangles: usize,
        budget: usize,
    },
}

struct Topology {
    distinct_positions: usize,
    weld_degenerate: usize,
    unique_edges: usize,
    boundary: usize,
    manifold_consistent: usize,
    inconsistent: usize,
    nonmanifold: usize,
    components: usize,
    closed_components: usize,
    largest: Vec<(ComponentTally, Aabb)>,
}

#[derive(Clone, Copy, Default)]
struct ComponentTally {
    triangles: u32,
    boundary: u32,
    nonmanifold: u32,
    inconsistent: u32,
}

impl ComponentTally {
    fn closed(&self) -> bool {
        self.boundary == 0 && self.nonmanifold == 0 && self.inconsistent == 0
    }
}

impl Topology {
    fn edge_closed_oriented(&self) -> bool {
        self.unique_edges > 0
            && self.boundary == 0
            && self.nonmanifold == 0
            && self.inconsistent == 0
    }
}

fn position_key(p: &[f64; 3]) -> [u64; 3] {
    p.map(|c| if c == 0.0 { 0.0f64 } else { c }.to_bits())
}

fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        parent[x as usize] = parent[parent[x as usize] as usize];
        x = parent[x as usize];
    }
    x
}

/// Edge topology over exact-position vertex identity. Caller bounds `triangles.len()`.
fn topology(mesh: &Mesh, keep: usize) -> Topology {
    let n = mesh.positions.len();
    let mut order: Vec<u32> = (0..n as u32).collect();
    order.sort_unstable_by_key(|&i| position_key(&mesh.positions[i as usize]));
    let mut weld = vec![0u32; n];
    let mut distinct = 0usize;
    for (k, &i) in order.iter().enumerate() {
        if k > 0
            && position_key(&mesh.positions[i as usize])
                != position_key(&mesh.positions[order[k - 1] as usize])
        {
            distinct += 1;
        }
        weld[i as usize] = distinct as u32;
    }
    let distinct_positions = if n == 0 { 0 } else { distinct + 1 };
    drop(order);

    let t = mesh.triangles.len();
    let mut participating = vec![false; t];
    let mut weld_degenerate = 0;
    // (low vertex, high vertex, triangle, low→high direction)
    let mut edges: Vec<(u32, u32, u32, bool)> = Vec::with_capacity(3 * t);
    for (ti, tri) in mesh.triangles.iter().enumerate() {
        let w = tri.map(|i| weld[i as usize]);
        if w[0] == w[1] || w[1] == w[2] || w[0] == w[2] {
            weld_degenerate += 1;
            continue;
        }
        participating[ti] = true;
        for (a, b) in [(w[0], w[1]), (w[1], w[2]), (w[2], w[0])] {
            edges.push((a.min(b), a.max(b), ti as u32, a < b));
        }
    }
    drop(weld);
    edges.sort_unstable_by_key(|e| (e.0, e.1));

    let mut parent: Vec<u32> = (0..t as u32).collect();
    let groups = || edges.chunk_by(|x, y| (x.0, x.1) == (y.0, y.1));
    for g in groups() {
        let r0 = find(&mut parent, g[0].2);
        for e in &g[1..] {
            let r = find(&mut parent, e.2);
            if r != r0 {
                parent[r as usize] = r0;
            }
        }
    }

    let mut component_of_root = vec![u32::MAX; t];
    let mut tallies: Vec<ComponentTally> = Vec::new();
    for ti in 0..t {
        if participating[ti] {
            let r = find(&mut parent, ti as u32) as usize;
            if component_of_root[r] == u32::MAX {
                component_of_root[r] = tallies.len() as u32;
                tallies.push(ComponentTally::default());
            }
            tallies[component_of_root[r] as usize].triangles += 1;
        }
    }
    let (
        mut unique_edges,
        mut boundary,
        mut manifold_consistent,
        mut inconsistent,
        mut nonmanifold,
    ) = (0, 0, 0, 0, 0);
    for g in groups() {
        unique_edges += 1;
        let c = component_of_root[find(&mut parent, g[0].2) as usize] as usize;
        match g.len() {
            1 => {
                boundary += 1;
                tallies[c].boundary += 1;
            }
            2 if g[0].3 != g[1].3 => manifold_consistent += 1,
            2 => {
                inconsistent += 1;
                tallies[c].inconsistent += 1;
            }
            _ => {
                nonmanifold += 1;
                tallies[c].nonmanifold += 1;
            }
        }
    }
    let closed_components = tallies.iter().filter(|c| c.closed()).count();

    let mut ranked: Vec<usize> = (0..tallies.len()).collect();
    ranked.sort_by(|&a, &b| {
        tallies[b]
            .triangles
            .cmp(&tallies[a].triangles)
            .then(a.cmp(&b))
    });
    ranked.truncate(keep.min(MAX_PAGE));
    let mut slot = vec![usize::MAX; tallies.len()];
    for (s, &c) in ranked.iter().enumerate() {
        slot[c] = s;
    }
    let mut boxes: Vec<Option<Aabb>> = vec![None; ranked.len()];
    for ti in 0..t {
        if participating[ti] {
            let c = component_of_root[find(&mut parent, ti as u32) as usize] as usize;
            if slot[c] != usize::MAX {
                for &i in &mesh.triangles[ti] {
                    extend(&mut boxes[slot[c]], mesh.positions[i as usize]);
                }
            }
        }
    }
    let largest = ranked
        .iter()
        .zip(boxes)
        .map(|(&c, b)| (tallies[c], b.expect("component has a triangle")))
        .collect();

    Topology {
        distinct_positions,
        weld_degenerate,
        unique_edges,
        boundary,
        manifold_consistent,
        inconsistent,
        nonmanifold,
        components: tallies.len(),
        closed_components,
        largest,
    }
}

fn topology_json(r: &TopologyResult) -> Value {
    match r {
        TopologyResult::Skipped {
            reason,
            triangles,
            budget,
        } => json!({
            "status": "unchecked_budget_exceeded",
            "reason": reason,
            "triangles": triangles,
            "budget": budget,
        }),
        TopologyResult::Analysed(t) => {
            let items: Vec<Value> = t
                .largest
                .iter()
                .map(|(c, b)| {
                    json!({
                        "triangles": c.triangles,
                        "boundary_edges": c.boundary,
                        "nonmanifold_edges": c.nonmanifold,
                        "inconsistent_orientation_edges": c.inconsistent,
                        "local_bounds": bounds_json(*b),
                    })
                })
                .collect();
            json!({
                "status": "analysed",
                "vertex_identity": "exact_position",
                "distinct_positions": t.distinct_positions,
                "weld_degenerate_triangles": t.weld_degenerate,
                "edges": {
                    "unique": t.unique_edges,
                    "boundary": t.boundary,
                    "two_face_consistent": t.manifold_consistent,
                    "two_face_inconsistent_orientation": t.inconsistent,
                    "more_than_two_faces": t.nonmanifold,
                },
                "components": {
                    "count": t.components,
                    "connectivity": "shared_edge",
                    "edge_closed_oriented": t.closed_components,
                    "largest": {
                        "total": t.components,
                        "returned": items.len(),
                        "truncated": items.len() < t.components,
                        "items": items,
                    },
                },
            })
        }
    }
}

// ---------------------------------------------------------------- items

fn object_item(
    oi: usize,
    asset: &ModelAsset,
    locals: &[MeshLocal],
    world: Option<&ObjectWorld>,
    enclosing: Option<Aabb>,
    topo: Option<&TopologyResult>,
) -> Value {
    let o = &asset.objects[oi];
    let mesh = &asset.meshes[o.mesh];
    let l = linear(&o.transform);
    let det = determinant(&l);
    let axis_scales =
        [0, 1, 2].map(|c| (l[0][c] * l[0][c] + l[1][c] * l[1][c] + l[2][c] * l[2][c]).sqrt());
    // A closed surface's enclosed volume is translation invariant and scales by det.
    let (volume, volume_status) = match topo {
        Some(TopologyResult::Analysed(t)) if t.edge_closed_oriented() => {
            let v = det * locals[o.mesh].signed_volume;
            if v.is_finite() {
                (json!(v), "edge_closed_oriented")
            } else {
                (Value::Null, "overflow")
            }
        }
        Some(TopologyResult::Analysed(_)) => (Value::Null, "not_edge_closed_oriented"),
        _ => (Value::Null, "topology_not_analysed"),
    };
    json!({
        "index": oi,
        "id": o.id,
        "name": o.name,
        "mesh": o.mesh,
        "mesh_id": mesh.id,
        "placed_triangles": mesh.triangles.len(),
        "transform": {
            "translation": translation(&o.transform),
            "axis_scales": axis_scales,
            "determinant": det,
            "orientation_reversing": det < 0.0,
        },
        "world_bounds": world.map(|w| bounds_json(w.bounds)).unwrap_or(Value::Null),
        "enclosing_bounds": enclosing.map(enclosing_json).unwrap_or(Value::Null),
        "world_surface_area_mm2": world.and_then(|w| w.area),
        "signed_volume_mm3": volume,
        "volume_status": volume_status,
    })
}

fn mesh_item(
    mi: usize,
    asset: &ModelAsset,
    local: &MeshLocal,
    placed_by: u64,
    topo: &TopologyResult,
    list_limit: usize,
) -> Value {
    let mesh = &asset.meshes[mi];
    let (range, mut materials) = page(local.material_faces.len(), 0, list_limit);
    let rows: Vec<Value> = local.material_faces[range]
        .iter()
        .map(|&(m, n)| json!({"material": m, "faces": n}))
        .collect();
    materials.insert("items".into(), Value::Array(rows));
    materials.insert("unassigned_faces".into(), json!(local.unassigned_faces));
    let volume = match topo {
        TopologyResult::Analysed(t) if t.edge_closed_oriented() => json!(local.signed_volume),
        _ => Value::Null,
    };
    json!({
        "index": mi,
        "id": mesh.id,
        "stored_vertices": mesh.positions.len(),
        "referenced_vertices": local.referenced_count,
        "unreferenced_vertices": mesh.positions.len() - local.referenced_count,
        "triangles": mesh.triangles.len(),
        "index_degenerate_triangles": local.index_degenerate,
        "zero_area_triangles": local.zero_area,
        "local_bounds": local.bounds.map(bounds_json).unwrap_or(Value::Null),
        "local_surface_area_mm2": local.area,
        "local_signed_volume_mm3": volume,
        "placed_by_objects": placed_by,
        "corner_attributes": {
            "normals": mesh.corner_normals.is_some(),
            "uv0": mesh.corner_uv0.is_some(),
            "colours": mesh.corner_colours.is_some(),
        },
        "face_materials": Value::Object(materials),
        "topology": topology_json(topo),
    })
}

#[cfg(test)]
mod tests {
    use super::super::mesh::{Diagnostic, IDENTITY, Material, ModelObject};
    use super::*;

    const EPS: f64 = 1e-9;

    /// Axis-aligned box, 8 shared vertices, 12 outward counter-clockwise triangles.
    fn box_mesh(id: &str, lo: [f64; 3], hi: [f64; 3]) -> Mesh {
        let positions = (0..8)
            .map(|i| [0, 1, 2].map(|k| if i >> k & 1 == 1 { hi[k] } else { lo[k] }))
            .collect();
        let triangles = vec![
            [0, 2, 3],
            [0, 3, 1],
            [4, 5, 7],
            [4, 7, 6],
            [0, 1, 5],
            [0, 5, 4],
            [2, 6, 7],
            [2, 7, 3],
            [0, 4, 6],
            [0, 6, 2],
            [1, 3, 7],
            [1, 7, 5],
        ];
        mesh(id, positions, triangles)
    }

    fn mesh(id: &str, positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
        let faces = triangles.len();
        Mesh {
            id: id.into(),
            positions,
            triangles,
            corner_normals: None,
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; faces],
        }
    }

    /// Independent corners per triangle, as an STL soup arrives.
    fn soup(m: &Mesh) -> Mesh {
        let positions: Vec<[f64; 3]> = m
            .triangles
            .iter()
            .flatten()
            .map(|&i| m.positions[i as usize])
            .collect();
        let triangles = (0..m.triangles.len() as u32)
            .map(|t| [3 * t, 3 * t + 1, 3 * t + 2])
            .collect();
        mesh(&format!("{}-soup", m.id), positions, triangles)
    }

    fn object(id: &str, mesh: usize, transform: Matrix4) -> ModelObject {
        ModelObject {
            id: id.into(),
            name: id.into(),
            mesh,
            transform,
        }
    }

    fn asset(meshes: Vec<Mesh>, objects: Vec<ModelObject>) -> ModelAsset {
        ModelAsset {
            meshes,
            objects,
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    /// [R·diag(s) | t].
    fn trs(t: [f64; 3], r: Linear, s: [f64; 3]) -> Matrix4 {
        let mut m = IDENTITY;
        for row in 0..3 {
            for col in 0..3 {
                m[row][col] = r[row][col] * s[col];
            }
            m[row][3] = t[row];
        }
        m
    }

    fn rot_z(deg: f64) -> Linear {
        let (s, c) = deg.to_radians().sin_cos();
        [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
    }

    fn rot_x(deg: f64) -> Linear {
        let (s, c) = deg.to_radians().sin_cos();
        [[1.0, 0.0, 0.0], [0.0, c, -s], [0.0, s, c]]
    }

    /// Rodrigues rotation about a unit axis.
    fn rot_axis(axis: [f64; 3], deg: f64) -> Linear {
        let len = norm(axis);
        let [x, y, z] = axis.map(|a| a / len);
        let (s, c) = deg.to_radians().sin_cos();
        let v = 1.0 - c;
        [
            [c + x * x * v, x * y * v - z * s, x * z * v + y * s],
            [y * x * v + z * s, c + y * y * v, y * z * v - x * s],
            [z * x * v - y * s, z * y * v + x * s, c + z * z * v],
        ]
    }

    const NO_ROT: Linear = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    /// Full homogeneous product over every triangle corner, independent of grouping,
    /// referenced flags and the linear/translation split.
    fn naive_world(a: &ModelAsset) -> Aabb {
        let mut b = None;
        for o in &a.objects {
            let m = &a.meshes[o.mesh];
            for &i in m.triangles.iter().flatten() {
                let p = m.positions[i as usize];
                let h = [p[0], p[1], p[2], 1.0];
                let w: Vec<f64> = (0..4)
                    .map(|r| {
                        o.transform[r][0] * h[0]
                            + o.transform[r][1] * h[1]
                            + o.transform[r][2] * h[2]
                            + o.transform[r][3] * h[3]
                    })
                    .collect();
                assert_eq!(w[3], 1.0);
                extend(&mut b, [w[0], w[1], w[2]]);
            }
        }
        b.unwrap()
    }

    fn close(a: [f64; 3], b: [f64; 3]) {
        for k in 0..3 {
            let tol = EPS * (1.0 + b[k].abs());
            assert!((a[k] - b[k]).abs() <= tol, "{a:?} vs {b:?}");
        }
    }

    fn arr(v: &Value) -> [f64; 3] {
        [0, 1, 2].map(|k| v[k].as_f64().unwrap())
    }

    fn code(r: ModelResult<impl std::fmt::Debug>) -> (String, Option<String>) {
        let e = r.expect_err("expected a typed refusal");
        assert_eq!(e.exit_code, 2);
        (e.code, e.field)
    }

    // ------------------------------------------------ positive: analytical parts

    #[test]
    fn rotated_scaled_box_matches_analytic_bounds_area_and_volume() {
        let m = box_mesh("b", [-5.0, -2.0, -1.0], [5.0, 2.0, 1.0]);
        let t = [10.0, -3.0, 7.0];
        let a = asset(
            vec![m],
            vec![object("o", 0, trs(t, rot_z(30.0), [2.0, 1.0, 3.0]))],
        );
        // Scaled half extents (10, 2, 3), then a 30° turn about Z.
        let (c, s) = (3f64.sqrt() / 2.0, 0.5);
        let half = [c * 10.0 + s * 2.0, s * 10.0 + c * 2.0, 3.0];
        let (lo, hi) = bounds(&a).unwrap();
        close(lo, [0, 1, 2].map(|k| t[k] - half[k]));
        close(hi, [0, 1, 2].map(|k| t[k] + half[k]));

        let v = summary(&a).unwrap();
        assert_eq!(v["world_bounds_status"], "exact");
        close(arr(&v["world_bounds"]["dimensions"]), half.map(|h| 2.0 * h));
        let o = &v["objects"]["items"][0];
        let area = o["world_surface_area_mm2"].as_f64().unwrap();
        assert!(
            (area - 2.0 * (20.0 * 4.0 + 4.0 * 6.0 + 20.0 * 6.0)).abs() < 1e-9,
            "{area}"
        );
        assert!((o["signed_volume_mm3"].as_f64().unwrap() - 480.0).abs() < 1e-9);
        assert_eq!(o["volume_status"], "edge_closed_oriented");
        assert!((o["transform"]["determinant"].as_f64().unwrap() - 6.0).abs() < 1e-12);
        close(arr(&o["transform"]["axis_scales"]), [2.0, 1.0, 3.0]);
        assert!((v["placed_surface_area_mm2"].as_f64().unwrap() - area).abs() == 0.0);
    }

    #[test]
    fn instanced_mesh_bounds_union_counts_and_mirrored_volume() {
        let m = box_mesh("unit", [0.0; 3], [1.0; 3]);
        let a = asset(
            vec![m],
            vec![
                object("a", 0, IDENTITY),
                object("b", 0, trs([5.0, 0.0, 0.0], rot_x(90.0), [1.0; 3])),
                object("c", 0, trs([0.0, 10.0, 0.0], NO_ROT, [-2.0, 1.0, 1.0])),
            ],
        );
        let (lo, hi) = bounds(&a).unwrap();
        close(lo, [-2.0, -1.0, 0.0]);
        close(hi, [6.0, 11.0, 1.0]);

        let v = summary(&a).unwrap();
        assert_eq!(v["counts"]["meshes"], 1);
        assert_eq!(v["counts"]["objects"], 3);
        assert_eq!(v["counts"]["stored_triangles"], 12);
        assert_eq!(v["counts"]["placed_triangles"], 36);
        assert_eq!(v["meshes"]["items"][0]["placed_by_objects"], 3);
        let items = &v["objects"]["items"];
        close(arr(&items[1]["world_bounds"]["min"]), [5.0, -1.0, 0.0]);
        close(arr(&items[1]["world_bounds"]["max"]), [6.0, 0.0, 1.0]);
        // Mirroring a closed outward surface inverts it; the signed volume says so.
        assert_eq!(items[2]["transform"]["orientation_reversing"], true);
        assert!((items[2]["signed_volume_mm3"].as_f64().unwrap() + 2.0).abs() < 1e-12);
        assert!((items[2]["world_surface_area_mm2"].as_f64().unwrap() - 10.0).abs() < 1e-12);
        assert!((v["placed_surface_area_mm2"].as_f64().unwrap() - 22.0).abs() < 1e-12);
    }

    #[test]
    fn oblique_rotation_uses_vertices_not_local_box_corners() {
        // A tetrahedron's transformed local AABB is strictly larger than its true bounds.
        let tet = mesh(
            "tet",
            vec![
                [0.0, 0.0, 0.0],
                [10.0, 0.0, 0.0],
                [0.0, 10.0, 0.0],
                [0.0, 0.0, 10.0],
            ],
            vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        );
        let tr = trs(
            [1.0, 2.0, 3.0],
            rot_axis([1.0, 2.0, 3.0], 37.0),
            [1.5, 0.5, 2.0],
        );
        let a = asset(vec![tet], vec![object("t", 0, tr)]);
        let exact = bounds(&a).unwrap();
        let naive = naive_world(&a);
        close(exact.0, naive.0);
        close(exact.1, naive.1);

        let v = summary_with(
            &a,
            &ObserveOptions {
                max_transformed_elements: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(v["world_bounds_status"], "budget_exceeded");
        assert!(v["world_bounds"].is_null());
        assert!(v["placed_surface_area_mm2"].is_null());
        let enc = &v["enclosing_bounds"];
        assert_eq!(enc["exact"], false);
        let (elo, ehi) = (arr(&enc["min"]), arr(&enc["max"]));
        for k in 0..3 {
            assert!(elo[k] <= exact.0[k] && ehi[k] >= exact.1[k]);
        }
        assert!((0..3).any(|k| elo[k] < exact.0[k] - 1e-6 || ehi[k] > exact.1[k] + 1e-6));
        // The volume does not depend on the placement budget.
        assert_eq!(
            v["objects"]["items"][0]["volume_status"],
            "edge_closed_oriented"
        );
    }

    #[test]
    fn grouped_instances_are_bit_identical_to_naive_transform() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64 * 100.0 - 50.0
        };
        let mut positions: Vec<[f64; 3]> = (0..200).map(|_| [rnd(), rnd(), rnd()]).collect();
        positions.push([1e6, -1e6, 1e6]); // unreferenced
        let triangles: Vec<[u32; 3]> = (0..150)
            .map(|_| [0, 0, 0].map(|_: u32| ((rnd() + 50.0) * 1.99) as u32))
            .collect();
        let mut transforms: Vec<Matrix4> = (0..4)
            .map(|_| {
                let mut m = IDENTITY;
                for row in m.iter_mut().take(3) {
                    for v in row.iter_mut() {
                        *v = rnd() / 10.0;
                    }
                }
                m
            })
            .collect();
        let mut shifted = transforms[1];
        shifted[0][3] += 123.25;
        shifted[2][3] -= 7.5;
        transforms.push(shifted);
        let objects = transforms
            .iter()
            .enumerate()
            .map(|(i, t)| object(&format!("o{i}"), 0, *t))
            .collect();
        let a = asset(vec![mesh("r", positions, triangles)], objects);

        assert_eq!(bounds(&a).unwrap(), naive_world(&a));
        let v = summary(&a).unwrap();
        let referenced = v["meshes"]["items"][0]["referenced_vertices"]
            .as_u64()
            .unwrap();
        assert!(referenced <= 200);
        // Five objects, four distinct linear parts: one shared pass.
        assert_eq!(
            v["work"]["transformed_elements"].as_u64().unwrap(),
            4 * (referenced + 150)
        );
        for (i, item) in v["objects"]["items"].as_array().unwrap().iter().enumerate() {
            let single = asset(a.meshes.clone(), vec![a.objects[i].clone()]);
            let (lo, hi) = naive_world(&single);
            assert_eq!(arr(&item["world_bounds"]["min"]), lo);
            assert_eq!(arr(&item["world_bounds"]["max"]), hi);
        }
    }

    #[test]
    fn normalization_recorded_in_transforms_is_not_applied_twice() {
        let scale10 = trs([0.0; 3], NO_ROT, [10.0; 3]);
        let mut a = asset(
            vec![box_mesh("b", [1.0, 2.0, 3.0], [2.0, 4.0, 8.0])],
            vec![object("o", 0, scale10)],
        );
        a.normalization = scale10;
        assert_eq!(
            bounds(&a).unwrap(),
            ([10.0, 20.0, 30.0], [20.0, 40.0, 80.0])
        );
        let v = summary(&a).unwrap();
        assert_eq!(v["normalization"]["uniform_scale"], 10.0);
        assert_eq!(v["normalization"]["reapplied_by_observe"], false);
        assert_eq!(arr(&v["world_bounds"]["dimensions"]), [10.0, 20.0, 50.0]);
    }

    #[test]
    fn singular_transform_reports_true_zero_extent() {
        let a = asset(
            vec![box_mesh("b", [0.0; 3], [2.0; 3])],
            vec![object(
                "flat",
                0,
                trs([0.0, 0.0, 4.0], NO_ROT, [1.0, 1.0, 0.0]),
            )],
        );
        assert_eq!(bounds(&a).unwrap(), ([0.0, 0.0, 4.0], [2.0, 2.0, 4.0]));
        let v = summary(&a).unwrap();
        let o = &v["objects"]["items"][0];
        assert_eq!(o["transform"]["determinant"], 0.0);
        assert_eq!(o["signed_volume_mm3"], 0.0);
    }

    // ------------------------------------------------ damaged but finite input

    #[test]
    fn damaged_soup_is_inspectable_with_exact_counts() {
        let positions = vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, -1.0, 0.0],
            [10.0, 10.0, 10.0],
            [11.0, 10.0, 10.0],
            [10.0, 11.0, 10.0],
            [20.0, 0.0, 0.0],
            [21.0, 0.0, 0.0],
            [22.0, 0.0, 0.0],
            [1e6, 1e6, 1e6], // unreferenced: must not become a dimension
        ];
        let triangles = vec![
            [0, 1, 2],
            [1, 0, 3],
            [0, 1, 4],  // edge {0,1} shared by three faces
            [5, 6, 7],  // isolated face ...
            [5, 5, 6],  // index-degenerate
            [8, 9, 10], // collinear, zero area
            [5, 6, 7],  // ... duplicated with the same winding
        ];
        let a = asset(
            vec![mesh("d", positions, triangles)],
            vec![object("o", 0, IDENTITY)],
        );
        assert_eq!(bounds(&a).unwrap(), ([0.0, -1.0, 0.0], [22.0, 11.0, 10.0]));

        let v = summary(&a).unwrap();
        let m = &v["meshes"]["items"][0];
        assert_eq!(m["referenced_vertices"], 11);
        assert_eq!(m["unreferenced_vertices"], 1);
        assert_eq!(m["index_degenerate_triangles"], 1);
        assert_eq!(m["zero_area_triangles"], 2);
        assert_eq!(m["face_materials"]["unassigned_faces"], 7);
        assert!(m["local_signed_volume_mm3"].is_null());
        let t = &m["topology"];
        assert_eq!(t["status"], "analysed");
        assert_eq!(t["distinct_positions"], 12);
        assert_eq!(t["weld_degenerate_triangles"], 1);
        assert_eq!(t["edges"]["unique"], 13);
        assert_eq!(t["edges"]["boundary"], 9);
        assert_eq!(t["edges"]["two_face_consistent"], 0);
        assert_eq!(t["edges"]["two_face_inconsistent_orientation"], 3);
        assert_eq!(t["edges"]["more_than_two_faces"], 1);
        assert_eq!(t["components"]["count"], 3);
        assert_eq!(t["components"]["edge_closed_oriented"], 0);
        let largest = &t["components"]["largest"]["items"];
        assert_eq!(largest[0]["triangles"], 3);
        assert_eq!(largest[0]["nonmanifold_edges"], 1);
        assert_eq!(largest[1]["triangles"], 2);
        assert_eq!(largest[1]["inconsistent_orientation_edges"], 3);
        assert_eq!(arr(&largest[1]["local_bounds"]["max"]), [11.0, 11.0, 10.0]);
        assert_eq!(largest[2]["triangles"], 1);
        assert_eq!(
            v["objects"]["items"][0]["volume_status"],
            "not_edge_closed_oriented"
        );
        assert!(v["objects"]["items"][0]["signed_volume_mm3"].is_null());
    }

    #[test]
    fn stl_style_soup_topology_uses_exact_position_identity() {
        let b = box_mesh("b", [0.0; 3], [2.0, 3.0, 4.0]);
        let a = asset(vec![soup(&b)], vec![object("o", 0, IDENTITY)]);
        let v = summary(&a).unwrap();
        let m = &v["meshes"]["items"][0];
        assert_eq!(m["stored_vertices"], 36);
        let t = &m["topology"];
        assert_eq!(t["distinct_positions"], 8);
        assert_eq!(t["edges"]["unique"], 18);
        assert_eq!(t["edges"]["boundary"], 0);
        assert_eq!(t["edges"]["two_face_consistent"], 18);
        assert_eq!(t["components"]["count"], 1);
        assert_eq!(t["components"]["edge_closed_oriented"], 1);
        assert!((m["local_signed_volume_mm3"].as_f64().unwrap() - 24.0).abs() < 1e-12);
    }

    // ------------------------------------------------ adverse: no fabricated dimensions

    #[test]
    fn nonfinite_and_non_affine_transforms_are_refused() {
        let m = || box_mesh("b", [0.0; 3], [1.0; 3]);
        let mut nan = IDENTITY;
        nan[1][1] = f64::NAN;
        let mut inf_t = IDENTITY;
        inf_t[2][3] = f64::INFINITY;
        let mut perspective = IDENTITY;
        perspective[3][2] = 0.5;
        for (bad, want) in [
            (nan, "nonfinite_transform"),
            (inf_t, "nonfinite_transform"),
            (perspective, "non_affine_transform"),
        ] {
            let a = asset(
                vec![m()],
                vec![object("ok", 0, IDENTITY), object("bad", 0, bad)],
            );
            assert_eq!(
                code(bounds(&a)),
                (want.into(), Some("objects[1].transform".into()))
            );
            assert_eq!(code(summary(&a)).0, want);
        }
        let mut a = asset(vec![m()], vec![object("o", 0, IDENTITY)]);
        a.normalization[0][0] = f64::NAN;
        assert_eq!(
            code(summary(&a)),
            ("nonfinite_transform".into(), Some("normalization".into()))
        );
    }

    #[test]
    fn overflowing_world_coordinates_are_refused_not_infinite() {
        let far = box_mesh("b", [0.0; 3], [1e10; 3]);
        let a = asset(
            vec![far.clone()],
            vec![object("o", 0, trs([0.0; 3], NO_ROT, [1e300; 3]))],
        );
        assert_eq!(code(bounds(&a)).0, "nonfinite_world_coordinate");
        assert_eq!(code(summary(&a)).0, "nonfinite_world_coordinate");
        // A small, finite triangle near f64::MAX: local metrics are finite, translation overflows.
        let edge = mesh(
            "edge",
            vec![[1e308, 0.0, 0.0], [1e308, 1.0, 0.0], [1e308, 0.0, 1.0]],
            vec![[0, 1, 2]],
        );
        let a = asset(
            vec![edge],
            vec![object("o", 0, trs([1e308, 0.0, 0.0], NO_ROT, [1.0; 3]))],
        );
        assert_eq!(
            code(bounds(&a)),
            (
                "nonfinite_world_coordinate".into(),
                Some("objects[0].transform".into())
            )
        );
        assert_eq!(code(summary(&a)).0, "nonfinite_world_coordinate");
    }

    #[test]
    fn inconsistent_buffers_are_refused_with_location() {
        let base = || {
            asset(
                vec![box_mesh("b", [0.0; 3], [1.0; 3])],
                vec![object("o", 0, IDENTITY)],
            )
        };

        let mut a = base();
        a.meshes[0].positions[7][2] = f64::NAN;
        assert_eq!(
            code(bounds(&a)),
            (
                "nonfinite_position".into(),
                Some("meshes[0].positions[7]".into())
            )
        );

        let mut a = base();
        a.meshes[0].positions.push([f64::INFINITY, 0.0, 0.0]); // unreferenced still invalid
        assert_eq!(code(summary(&a)).0, "nonfinite_position");

        let mut a = base();
        a.meshes[0].triangles[4][1] = 8;
        assert_eq!(
            code(bounds(&a)),
            (
                "triangle_index_out_of_range".into(),
                Some("meshes[0].triangles[4]".into())
            )
        );

        let mut a = base();
        a.objects[0].mesh = 1;
        assert_eq!(
            code(summary(&a)),
            (
                "mesh_index_out_of_range".into(),
                Some("objects[0].mesh".into())
            )
        );

        let mut a = base();
        a.meshes[0].face_materials.pop();
        assert_eq!(code(summary(&a)).0, "face_material_count_mismatch");

        let mut a = base();
        a.meshes[0].face_materials[3] = Some(0);
        assert_eq!(
            code(summary(&a)),
            (
                "material_index_out_of_range".into(),
                Some("meshes[0].face_materials[3]".into())
            )
        );

        let mut a = base();
        a.meshes[0].corner_uv0 = Some(vec![[0.0, 0.0]; 35]);
        assert_eq!(
            code(summary(&a)),
            (
                "corner_attribute_count_mismatch".into(),
                Some("meshes[0].corner_uv0".into())
            )
        );
    }

    #[test]
    fn empty_and_triangle_free_assets_have_no_dimensions() {
        let empty = asset(vec![], vec![]);
        assert_eq!(code(bounds(&empty)).0, "no_placed_geometry");
        assert_eq!(code(bounds_with_budget(&empty, 0)).0, "no_placed_geometry");
        let v = summary(&empty).unwrap();
        assert_eq!(v["world_bounds_status"], "no_placed_geometry");
        assert!(v["world_bounds"].is_null());
        assert_eq!(v["counts"]["objects"], 0);

        // Stored points without triangles and an unplaced box contribute nothing.
        let points = mesh("pts", vec![[1000.0; 3], [-1000.0; 3]], vec![]);
        let a = asset(
            vec![points, box_mesh("unplaced", [0.0; 3], [1.0; 3])],
            vec![object("o", 0, IDENTITY)],
        );
        assert_eq!(code(bounds(&a)).0, "no_placed_geometry");
        let v = summary(&a).unwrap();
        assert!(v["world_bounds"].is_null());
        assert_eq!(v["placed_surface_area_mm2"], 0.0);
        assert_eq!(v["counts"]["objects_without_placed_geometry"], 1);
        assert!(v["objects"]["items"][0]["world_bounds"].is_null());
        assert!(v["meshes"]["items"][0]["local_bounds"].is_null());
        assert_eq!(v["meshes"]["items"][1]["placed_by_objects"], 0);
    }

    #[test]
    fn placement_budget_edge_is_exact_or_refused() {
        let a = asset(
            vec![box_mesh("b", [0.0; 3], [1.0; 3])],
            vec![object("o", 0, IDENTITY)],
        );
        // Bounds need one transform per referenced vertex: 8 for one group.
        assert_eq!(
            code(bounds_with_budget(&a, 7)),
            (
                "observation_budget_exceeded".into(),
                Some("max_transformed_elements".into())
            )
        );
        assert_eq!(bounds_with_budget(&a, 8).unwrap(), ([0.0; 3], [1.0; 3]));
        // Summaries also transform triangle normals for area: 8 + 12.
        let at = |budget| {
            summary_with(
                &a,
                &ObserveOptions {
                    max_transformed_elements: budget,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        assert_eq!(at(19)["world_bounds_status"], "budget_exceeded");
        assert_eq!(at(19)["work"]["needed"], 20);
        assert_eq!(at(20)["world_bounds_status"], "exact");
    }

    #[test]
    fn topology_budgets_skip_rather_than_guess() {
        let a = asset(
            vec![
                box_mesh("a", [0.0; 3], [1.0; 3]),
                box_mesh("b", [0.0; 3], [1.0; 3]),
            ],
            vec![object("o", 0, IDENTITY)],
        );
        let v = summary_with(
            &a,
            &ObserveOptions {
                max_topology_triangles_per_mesh: 11,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            v["meshes"]["items"][0]["topology"]["reason"],
            "per_mesh_budget"
        );
        assert_eq!(
            v["objects"]["items"][0]["volume_status"],
            "topology_not_analysed"
        );
        assert!(v["objects"]["items"][0]["signed_volume_mm3"].is_null());
        assert!(v["meshes"]["items"][0]["local_signed_volume_mm3"].is_null());
        // Bounds are unaffected by the topology budget.
        assert_eq!(v["world_bounds_status"], "exact");

        let v = summary_with(
            &a,
            &ObserveOptions {
                max_topology_triangles_total: 20,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(v["meshes"]["items"][0]["topology"]["status"], "analysed");
        assert_eq!(
            v["meshes"]["items"][1]["topology"]["reason"],
            "total_budget"
        );
        assert_eq!(v["meshes"]["items"][1]["topology"]["budget"], 8);
    }

    // ------------------------------------------------ compact, paginated output

    #[test]
    fn object_pages_report_truncation_and_clamp() {
        let objects = (0..40)
            .map(|i| {
                object(
                    &format!("o{i}"),
                    0,
                    trs([i as f64 * 3.0, 0.0, 0.0], NO_ROT, [1.0; 3]),
                )
            })
            .collect();
        let a = asset(vec![box_mesh("b", [0.0; 3], [1.0; 3])], objects);
        let v = summary(&a).unwrap();
        let p = &v["objects"];
        assert_eq!(
            (
                p["total"].clone(),
                p["returned"].clone(),
                p["truncated"].clone()
            ),
            (json!(40), json!(32), json!(true))
        );
        assert_eq!(p["next_offset"], 32);
        // The page is a view; the world bounds still cover all 40 objects.
        assert_eq!(arr(&v["world_bounds"]["max"]), [118.0, 1.0, 1.0]);

        let v = summary_with(
            &a,
            &ObserveOptions {
                object_offset: 32,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(v["objects"]["returned"], 8);
        assert!(v["objects"]["next_offset"].is_null());
        assert_eq!(v["objects"]["items"][0]["id"], "o32");

        let v = summary_with(
            &a,
            &ObserveOptions {
                object_offset: 99,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(v["objects"]["returned"], 0);

        let v = summary_with(
            &a,
            &ObserveOptions {
                object_limit: usize::MAX,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(v["objects"]["limit"], MAX_PAGE);
        assert_eq!(v["objects"]["returned"], 40);
        assert_eq!(v["objects"]["truncated"], false);
    }

    /// Open strip of `n` quads (2n triangles), consistently wound, one component.
    fn strip(n: u32) -> Mesh {
        let mut positions = Vec::new();
        for i in 0..=n {
            positions.push([i as f64 * 0.01, 0.0, 0.0]);
            positions.push([i as f64 * 0.01, 1.0, 0.0]);
        }
        let triangles = (0..n)
            .flat_map(|i| {
                [
                    [2 * i, 2 * i + 2, 2 * i + 1],
                    [2 * i + 1, 2 * i + 2, 2 * i + 3],
                ]
            })
            .collect();
        mesh("strip", positions, triangles)
    }

    #[test]
    fn default_topology_cap_is_small_and_opt_in_is_bounded() {
        let a = asset(vec![strip(50_001)], vec![object("o", 0, IDENTITY)]);
        let v = summary(&a).unwrap();
        let t = &v["meshes"]["items"][0]["topology"];
        assert_eq!(t["status"], "unchecked_budget_exceeded");
        assert_eq!(t["triangles"], 100_002);
        assert_eq!(t["budget"], DEFAULT_MAX_TOPOLOGY_TRIANGLES_PER_MESH as u64);
        // Numeric bounds and counts stay exact regardless of the topology cap.
        assert_eq!(v["world_bounds_status"], "exact");
        assert_eq!(arr(&v["world_bounds"]["max"]), [50_001.0 * 0.01, 1.0, 0.0]);

        let opt_in = ObserveOptions {
            max_topology_triangles_per_mesh: 200_000,
            max_topology_triangles_total: 200_000,
            ..Default::default()
        };
        let v = summary_with(&a, &opt_in).unwrap();
        let t = &v["meshes"]["items"][0]["topology"];
        assert_eq!(t["status"], "analysed");
        assert_eq!(t["components"]["count"], 1);
        assert_eq!(t["edges"]["boundary"], 2 * 50_001 + 2);
    }

    #[test]
    fn large_meshes_yield_a_small_summary_without_reserved_keys() {
        let n = 10_000u32;
        let mut a = asset(vec![strip(n)], vec![object("o", 0, IDENTITY)]);
        a.diagnostics = (0..100)
            .map(|i| Diagnostic {
                code: format!("d{i}"),
                message: "m".into(),
            })
            .collect();
        let v = summary(&a).unwrap();
        let text = serde_json::to_string(&v).unwrap();
        assert!(text.len() < 16 * 1024, "summary is {} bytes", text.len());
        assert_eq!(v["counts"]["stored_triangles"], 20_000);
        assert_eq!(
            v["meshes"]["items"][0]["topology"]["components"]["count"],
            1
        );
        assert_eq!(
            v["meshes"]["items"][0]["topology"]["edges"]["boundary"],
            2 * n as u64 + 2
        );
        assert_eq!(v["import_diagnostics"]["returned"], 16);
        assert_eq!(v["import_diagnostics"]["truncated"], true);
        let top = v.as_object().unwrap();
        for reserved in [
            "schema",
            "contract_version",
            "command",
            "ok",
            "error",
            "errors",
            "warnings",
            "recovery",
            "meta",
        ] {
            assert!(!top.contains_key(reserved), "{reserved}");
        }
    }

    #[test]
    fn material_usage_counts_stored_and_placed_faces() {
        let mut m = box_mesh("b", [0.0; 3], [1.0; 3]);
        for (i, f) in m.face_materials.iter_mut().enumerate() {
            *f = match i % 3 {
                0 => Some(0),
                1 => Some(1),
                _ => None,
            };
        }
        let mut a = asset(
            vec![m],
            vec![
                object("a", 0, IDENTITY),
                object("b", 0, trs([2.0, 0.0, 0.0], NO_ROT, [1.0; 3])),
            ],
        );
        a.materials = vec![
            Material {
                name: "skin".into(),
                definition: json!({}),
            },
            Material {
                name: "robe".into(),
                definition: json!({}),
            },
            Material {
                name: "unused".into(),
                definition: json!({"large": [1, 2, 3]}),
            },
        ];
        let v = summary(&a).unwrap();
        let mats = &v["materials"];
        assert_eq!(mats["items"][0]["stored_faces"], 4);
        assert_eq!(mats["items"][0]["placed_faces"], 8);
        assert_eq!(mats["items"][1]["name"], "robe");
        assert_eq!(mats["items"][2]["placed_faces"], 0);
        assert!(mats["items"][2].get("definition").is_none());
        assert_eq!(mats["unassigned_stored_faces"], 4);
        assert_eq!(mats["unassigned_placed_faces"], 8);
        assert_eq!(
            v["meshes"]["items"][0]["face_materials"]["items"][1],
            json!({"material": 1, "faces": 4})
        );
    }

    // ------------------------------------------------ through the real importer
    //
    // These exercise sol2's parser and loader (import::stl::parse_stl, import::load_source).
    // They compile only once that lane is integrated at the paths in api.md / sol2-api.md.

    mod with_import {
        use super::super::super::import;
        use super::super::super::mesh::ImportOptions;
        use super::super::*;

        /// Binary STL of the box (1,2,3)-(11,22,8), outward winding; all values f32-exact.
        fn binary_box_stl() -> Vec<u8> {
            let b = super::box_mesh("b", [1.0, 2.0, 3.0], [11.0, 22.0, 8.0]);
            let mut out = vec![b'x'; 80];
            out.extend_from_slice(&(b.triangles.len() as u32).to_le_bytes());
            for t in &b.triangles {
                out.extend_from_slice(&[0u8; 12]);
                for &i in t {
                    for c in b.positions[i as usize] {
                        out.extend_from_slice(&(c as f32).to_le_bytes());
                    }
                }
                out.extend_from_slice(&[0u8; 2]);
            }
            out
        }

        fn options(height: Option<f64>) -> ImportOptions {
            ImportOptions {
                stl_unit_mm: Some(1.0),
                height_mm: height,
                ..Default::default()
            }
        }

        #[test]
        fn parsed_stl_soup_bounds_and_closed_volume() {
            let a = import::stl::parse_stl(&binary_box_stl(), &options(None)).unwrap();
            assert_eq!(bounds(&a).unwrap(), ([1.0, 2.0, 3.0], [11.0, 22.0, 8.0]));
            let v = summary(&a).unwrap();
            let m = &v["meshes"]["items"][0];
            assert_eq!(m["topology"]["distinct_positions"], 8);
            assert_eq!(m["topology"]["components"]["edge_closed_oriented"], 1);
            assert!((m["local_signed_volume_mm3"].as_f64().unwrap() - 1000.0).abs() < 1e-9);
        }

        #[test]
        fn loaded_height_normalization_is_applied_once() {
            let dir = std::env::temp_dir().join(format!("fm-observe-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("box.stl");
            std::fs::write(&path, binary_box_stl()).unwrap();
            let result = import::load_source(&path, &options(Some(50.0)));
            std::fs::remove_dir_all(&dir).ok();
            let (a, _bytes, _format) = result.unwrap();
            // Z extent 5 → 50: scale 10 about the world origin, no grounding or centring.
            assert_eq!(
                bounds(&a).unwrap(),
                ([10.0, 20.0, 30.0], [110.0, 220.0, 80.0])
            );
            let v = summary(&a).unwrap();
            assert_eq!(v["normalization"]["uniform_scale"], 10.0);
            let volume = v["objects"]["items"][0]["signed_volume_mm3"]
                .as_f64()
                .unwrap();
            assert!((volume - 1_000_000.0).abs() < 1e-6, "{volume}");
        }
    }
}
