//! `3dp model view-export`: a NON-checked, viewing-only GLB of one exact revision, coloured per
//! named feature, plus a JSON sidecar binding the revision, the GLB bytes and the pinned
//! Blender loader (`kernel/blender/live_view_load.py`). It exists so a person can look at the
//! current revision in a running Blender (docs/fmodeller/LIVE-VIEW.md).
//!
//! It is never authoritative: not a checked export (`model export` is unchanged and remains the
//! only manufacturing handoff), not an observation artefact, not a pick source. Exact-bit-equal
//! world positions are welded and faces that become degenerate or duplicate after welding are
//! dropped from the picture (both counted in the sidecar), so the GLB is a display mesh only.
use super::feature::{self, FeatureLimits, Resolution};
use super::mesh::{ImportLimits, ModelAsset, ModelError, ModelResult};
use super::observation::ModelBinding;
use super::store;
use crate::evidence;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub const SIDECAR_SCHEMA: &str = "3dp/model-view-export/1";
pub const SIDECAR_SUFFIX: &str = ".view.json";
pub const UNASSIGNED: &str = "unassigned";
/// Loader bounds check allowance: the GLB stores float32 metres; this is far above that rounding
/// (about 1e-5 mm at 100 mm) and far below anything a person could see.
pub const BOUNDS_TOLERANCE_MM: f64 = 1e-3;

/// The pinned loader. `model view-export` refuses (exit 5) when the repository copy differs, so a
/// sidecar never names a loader whose behaviour was not reviewed together with this exporter.
pub struct PinnedLoader {
    pub path: &'static str,
    pub sha256: &'static str,
}
pub const LOADER: PinnedLoader = PinnedLoader {
    path: "kernel/blender/live_view_load.py",
    sha256: "4445a87bb5fdf6fe136371f25d266b1888b66d9ad65b15798a7291c66e6a0170",
};

/// Distinct display colours (sRGB) assigned to features in declaration order; cycles after 12.
const PALETTE: [&str; 12] = [
    "#e6194b", "#3cb44b", "#4363d8", "#f58231", "#911eb4", "#42d4f4", "#f032e6", "#bfef45",
    "#9a6324", "#469990", "#ffe119", "#800000",
];
const UNASSIGNED_COLOUR: &str = "#b4b4b4";
const NONE: u32 = u32::MAX;

pub struct ViewExportArgs {
    pub document: PathBuf,
    pub revision: String,
    pub output: PathBuf,
    pub force: bool,
}

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32, hint: &str) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = hint.into();
    e
}

fn io_error(path: &Path, e: std::io::Error) -> ModelError {
    fail(
        "view_export_io",
        "output",
        format!("{}: {e}", path.display()),
        3,
        "Check that the output directory is writable and has space; nothing was published.",
    )
}

pub fn sidecar_path(output: &Path) -> PathBuf {
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    output.with_file_name(format!("{stem}{SIDECAR_SUFFIX}"))
}

pub fn contract() -> Value {
    json!({"command":"model view-export --document DOC --revision rNNNN --output FILE.glb [--force]",
        "viewing_only":true,"manufacturing_artifact":false,"checked":false,"authoritative":false,
        "observation_artifact":false,"pick_source":false,
        "sidecar_schema":SIDECAR_SCHEMA,"sidecar":format!("FILE{SIDECAR_SUFFIX} beside FILE.glb"),
        "revision":"Must be the accepted head; an older or unknown revision is refused with exit 5 (model_revision_stale).",
        "output":"FILE.glb and its sidecar are refused with exit 5 if either exists unless --force; refused with exit 2 inside the model document. The document, its exports/ and the checked export path are untouched.",
        "glb":"glTF 2.0 binary, Y-up metres (world x, z, -y in mm / 1000), one node per object, one material per named feature in declaration order (first declared wins an overlapping face) plus 'unassigned'. Material extras carry fm_view_group and the feature id.",
        "display_mesh":"Exact-bit-equal positions welded per object; faces degenerate or duplicate after welding are dropped from the picture and counted.",
        "loader":{"path":LOADER.path,"sha256":LOADER.sha256,
            "headless":"blender --factory-startup -b --python-exit-code 1 --python kernel/blender/live_view_load.py -- --sidecar FILE.view.json [--sidecar ...] [--report OUT.json]",
            "interactive":"Optional blender_python snippet for an inspected Blender scene"},
        "not_claimed":"A live view is a picture for a person. It proves nothing about geometry checks or printability and is never an input to observe, pick, check, export or slicing."})
}

fn hex_to_linear(hex: &str) -> [f64; 4] {
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).expect("palette hex") as f64 / 255.0;
    let lin = |c: f64| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let r6 = |v: f64| (v * 1e6).round() / 1e6;
    [r6(lin(byte(1))), r6(lin(byte(3))), r6(lin(byte(5))), 1.0]
}

fn verify_loader() -> ModelResult<Value> {
    let root = crate::repository::root().map_err(|e| {
        fail(
            "view_export_root_unavailable",
            "root",
            e.message,
            3,
            "Run from the 3dprint-cli checkout or set THREEDP_ROOT so the pinned loader can be verified.",
        )
    })?;
    let path = root.join(LOADER.path);
    let bytes = fs::read(&path).map_err(|e| {
        fail(
            "view_export_loader_missing",
            "loader",
            format!("{}: {e}", path.display()),
            3,
            "Restore kernel/blender/live_view_load.py from the repository.",
        )
    })?;
    let actual = evidence::digest_bytes(&bytes);
    if actual != LOADER.sha256 {
        let mut e = fail(
            "view_export_loader_changed",
            "loader",
            format!(
                "{} has sha256 {actual}, but view-export pins {}; nothing was written.",
                path.display(),
                LOADER.sha256
            ),
            5,
            "Restore the pinned loader (git checkout -- kernel/blender/live_view_load.py), or re-pin it in rust-port/src/modeller/view_export.rs with a reviewed change.",
        );
        e.recovery = vec![super::mesh::ModelRecovery {
            argv: vec!["git".into(), "checkout".into(), "--".into(), LOADER.path.into()],
            effect: "Restore the pinned loader bytes; then repeat the view export.".into(),
        }];
        return Err(e);
    }
    Ok(json!({"path":LOADER.path,"absolute_path":path,"sha256":LOADER.sha256}))
}

fn check_output(document: &Path, output: &Path, sidecar: &Path, force: bool) -> ModelResult<()> {
    let invalid = |m: String| {
        fail(
            "view_export_invalid_output",
            "output",
            m,
            2,
            "Name a new FILE.glb in an existing directory outside the model document.",
        )
    };
    if output.extension().and_then(|e| e.to_str()) != Some("glb") {
        return Err(invalid(format!("{} must end in .glb", output.display())));
    }
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent)
        .map_err(|e| invalid(format!("Output directory {}: {e}", parent.display())))?;
    let doc = fs::canonicalize(document).map_err(|e| {
        fail(
            "model_document_missing",
            "document",
            format!("{}: {e}", document.display()),
            2,
            "Name an existing model document.",
        )
    })?;
    if parent.starts_with(&doc) {
        return Err(invalid(format!(
            "{} is inside the model document {}; a viewing file never enters the immutable document.",
            output.display(),
            doc.display()
        )));
    }
    for path in [output, sidecar] {
        match fs::symlink_metadata(path) {
            Ok(meta) if !force || !meta.is_file() => {
                let mut e = fail(
                    "view_export_output_exists",
                    "output",
                    format!("{} already exists.", path.display()),
                    5,
                    "Choose a new --output, or pass --force to replace an earlier view export of your own.",
                );
                if meta.is_file() {
                    e.hint = "Choose a new --output, or pass --force to replace this earlier view export.".into();
                }
                return Err(e);
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_error(path, e)),
        }
    }
    Ok(())
}

/// One display group: a resolved named feature, or the unassigned remainder.
struct Group {
    key: String,
    feature_id: Option<String>,
    name: String,
    protect: Option<bool>,
    kind: Option<String>,
    hex: &'static str,
    faces: u64,
    dropped_degenerate: u64,
    dropped_duplicate: u64,
}

struct Built {
    glb: Vec<u8>,
    groups: Vec<Group>,
    vertices_in: u64,
    vertices_written: u64,
    faces_in: u64,
    faces_written: u64,
    bounds: ([f64; 3], [f64; 3]),
}

fn pad4(v: &mut Vec<u8>, byte: u8) {
    while v.len() % 4 != 0 {
        v.push(byte);
    }
}

fn det3(m: &super::mesh::Matrix4) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// Build the GLB. `face_group[object][face]` is a group index or NONE (unassigned, the last group).
fn build_glb(asset: &ModelAsset, face_group: &[Vec<u32>], groups: &mut [Group], binding: &ModelBinding) -> Built {
    let unassigned = (groups.len() - 1) as u32;
    let mut bin: Vec<u8> = Vec::new();
    let mut buffer_views = Vec::new();
    let mut accessors = Vec::new();
    let mut meshes = Vec::new();
    let mut nodes = Vec::new();
    let (mut vertices_in, mut vertices_written, mut faces_in, mut faces_written) = (0u64, 0u64, 0u64, 0u64);
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for (oi, object) in asset.objects.iter().enumerate() {
        let mesh = &asset.meshes[object.mesh];
        let m = object.transform;
        let flip = det3(&m) < 0.0;
        vertices_in += mesh.positions.len() as u64;
        faces_in += mesh.triangles.len() as u64;
        // Weld exact-bit-equal glTF float32 positions (world mm -> glTF metres, x z -y).
        let mut index_of: HashMap<[u32; 3], u32> = HashMap::new();
        let mut remap = vec![NONE; mesh.positions.len()];
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut per_group: Vec<Vec<u32>> = vec![Vec::new(); groups.len()];
        let mut seen: HashSet<[u32; 3]> = HashSet::new();
        for (fi, tri) in mesh.triangles.iter().enumerate() {
            let mut idx = [0u32; 3];
            for (c, &v) in tri.iter().enumerate() {
                let v = v as usize;
                if remap[v] == NONE {
                    let p = mesh.positions[v];
                    let w = |r: usize| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3];
                    let g = [(w(0) / 1000.0) as f32, (w(2) / 1000.0) as f32, (-w(1) / 1000.0) as f32];
                    let g = g.map(|x| if x == 0.0 { 0.0 } else { x });
                    let key = g.map(f32::to_bits);
                    let next = positions.len() as u32;
                    let id = *index_of.entry(key).or_insert_with(|| {
                        positions.push(g);
                        next
                    });
                    remap[v] = id;
                }
                idx[c] = remap[v];
            }
            if flip {
                idx.swap(1, 2);
            }
            let gi = match face_group[oi][fi] {
                NONE => unassigned,
                g => g,
            };
            let group = &mut groups[gi as usize];
            if idx[0] == idx[1] || idx[1] == idx[2] || idx[0] == idx[2] {
                group.dropped_degenerate += 1;
                continue;
            }
            let mut sorted = idx;
            sorted.sort_unstable();
            if !seen.insert(sorted) {
                group.dropped_duplicate += 1;
                continue;
            }
            group.faces += 1;
            faces_written += 1;
            per_group[gi as usize].extend_from_slice(&idx);
        }
        drop(index_of);
        vertices_written += positions.len() as u64;
        // POSITION accessor shared by every primitive of this object.
        let mut pmin = [f32::INFINITY; 3];
        let mut pmax = [f32::NEG_INFINITY; 3];
        let start = bin.len();
        for p in &positions {
            for a in 0..3 {
                pmin[a] = pmin[a].min(p[a]);
                pmax[a] = pmax[a].max(p[a]);
                bin.extend_from_slice(&p[a].to_le_bytes());
            }
        }
        if !positions.is_empty() {
            // Back to world mm from the written float32 values, so the loader's check is exact.
            let world_lo = [pmin[0] as f64 * 1000.0, -(pmax[2] as f64) * 1000.0, pmin[1] as f64 * 1000.0];
            let world_hi = [pmax[0] as f64 * 1000.0, -(pmin[2] as f64) * 1000.0, pmax[1] as f64 * 1000.0];
            for a in 0..3 {
                lo[a] = lo[a].min(world_lo[a]);
                hi[a] = hi[a].max(world_hi[a]);
            }
        }
        let position_accessor = accessors.len();
        buffer_views.push(json!({"buffer":0,"byteOffset":start,"byteLength":bin.len() - start,"target":34962}));
        accessors.push(json!({"bufferView":buffer_views.len() - 1,"componentType":5126,"count":positions.len(),
            "type":"VEC3","min":pmin,"max":pmax}));
        let mut primitives = Vec::new();
        for (gi, indices) in per_group.iter().enumerate() {
            if indices.is_empty() {
                continue;
            }
            let start = bin.len();
            for i in indices {
                bin.extend_from_slice(&i.to_le_bytes());
            }
            buffer_views.push(json!({"buffer":0,"byteOffset":start,"byteLength":bin.len() - start,"target":34963}));
            accessors.push(json!({"bufferView":buffer_views.len() - 1,"componentType":5125,"count":indices.len(),"type":"SCALAR"}));
            primitives.push(json!({"attributes":{"POSITION":position_accessor},"indices":accessors.len() - 1,
                "material":gi,"mode":4}));
        }
        if primitives.is_empty() {
            continue;
        }
        meshes.push(json!({"name":format!("{} {}", object.name, binding.revision),"primitives":primitives}));
        nodes.push(json!({"name":object.name,"mesh":meshes.len() - 1,"extras":{"fm_object":object.id}}));
    }
    let materials: Vec<Value> = groups
        .iter()
        .map(|g| {
            json!({"name":format!("{} {}", g.key, g.name),
                "pbrMetallicRoughness":{"baseColorFactor":hex_to_linear(g.hex),"metallicFactor":0.0,"roughnessFactor":0.6},
                "doubleSided":true,
                "extras":{"fm_view_group":g.key,"fm_feature_id":g.feature_id,"fm_feature_name":g.name}})
        })
        .collect();
    let node_ids: Vec<usize> = (0..nodes.len()).collect();
    let gltf = json!({
        "asset":{"version":"2.0","generator":"3dp model view-export (viewing only; not checked; not a manufacturing artefact)",
            "extras":{"viewing_only":true,"manufacturing_artifact":false,"checked":false,
                "document_id":binding.document_id,"revision":binding.revision,"revision_sha256":binding.revision_sha256}},
        "scene":0,"scenes":[{"name":format!("fm-view {}", binding.revision),"nodes":node_ids}],
        "nodes":nodes,"meshes":meshes,"materials":materials,
        "accessors":accessors,"bufferViews":buffer_views,
        "buffers":[{"byteLength":bin.len()}]});
    let mut json_chunk = serde_json::to_vec(&gltf).expect("glTF JSON");
    pad4(&mut json_chunk, b' ');
    pad4(&mut bin, 0);
    let total = 12 + 8 + json_chunk.len() + 8 + bin.len();
    let mut glb = Vec::with_capacity(total);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json_chunk.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    glb.extend_from_slice(&json_chunk);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942u32.to_le_bytes());
    glb.extend_from_slice(&bin);
    Built {
        glb,
        groups: Vec::new(),
        vertices_in,
        vertices_written,
        faces_in,
        faces_written,
        bounds: (lo, hi),
    }
}

/// Optional Blender Python snippet for an inspected scene. It
/// re-verifies the loader's pin inside Blender before executing it, then loads the sidecar.
pub fn blender_python(loader: &str, sidecar: &str) -> String {
    let q = |s: &str| serde_json::to_string(s).expect("string literal");
    format!(
        "import hashlib, json\n\
         LOADER = {loader}\n\
         SIDECAR = {sidecar}\n\
         src = open(LOADER, 'rb').read()\n\
         if hashlib.sha256(src).hexdigest() != {pin}:\n    raise RuntimeError('live_view_load.py differs from its pin; not loading')\n\
         ns = {{'__name__': 'fm_live_view'}}\n\
         exec(compile(src, LOADER, 'exec'), ns)\n\
         print('FM_LIVE_VIEW_RESULT ' + json.dumps(ns['load_live_view'](SIDECAR)))\n",
        loader = q(loader),
        sidecar = q(sidecar),
        pin = q(LOADER.sha256)
    )
}

fn write_replacing(path: &Path, bytes: &[u8]) -> ModelResult<()> {
    let tmp = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        uuid::Uuid::new_v4()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| io_error(&tmp, e))?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        io_error(&tmp, e)
    })?;
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        io_error(path, e)
    })
}

pub fn run(args: ViewExportArgs) -> ModelResult<Value> {
    let started = Instant::now();
    let sidecar = sidecar_path(&args.output);
    check_output(&args.document, &args.output, &sidecar, args.force)?;
    let loader = verify_loader()?;
    // Bind to the accepted head; a stale or unknown revision is a conflict.
    let (_, head) = store::read_records(&args.document, None, &store::unbounded_limits())?;
    if head.revision != args.revision {
        let mut e = fail(
            "model_revision_stale",
            "revision",
            format!(
                "Requested revision {} is not the accepted head {}; a live view shows the current head only.",
                args.revision, head.revision
            ),
            5,
            "",
        );
        e.hint = format!(
            "Run model status and repeat with --revision {} to view the current head.",
            head.revision
        );
        e.recovery = vec![super::mesh::ModelRecovery {
            argv: vec!["3dp".into(), "model".into(), "status".into(), "--document".into(), args.document.display().to_string()],
            effect: "Read the accepted head revision; then repeat view-export with it.".into(),
        }];
        return Err(e);
    }
    let (asset, status) = store::load_document_with_status(&args.document, Some(&args.revision), &ImportLimits::default())?;
    let binding = ModelBinding::from_status(&status)?;
    let load_ms = started.elapsed().as_secs_f64() * 1000.0;

    let t = Instant::now();
    let (_, record) = store::read_records(&args.document, Some(&binding.revision), &ImportLimits::default())?;
    let resolved = feature::resolve_features(&args.document, &record, &binding, &asset, &FeatureLimits::default())?;
    let mut face_group: Vec<Vec<u32>> = asset
        .objects
        .iter()
        .map(|o| vec![NONE; asset.meshes[o.mesh].triangles.len()])
        .collect();
    let mut groups: Vec<Group> = Vec::new();
    let mut features = Vec::new();
    for (di, r) in resolved.iter().enumerate() {
        let declaration = record.features.iter().find(|d| d.id == r.feature_id);
        let kind = declaration.and_then(|d| d.kind.clone());
        match &r.status {
            Resolution::Resolved { set, .. } => {
                let gi = groups.len() as u32;
                let mut overlap = 0u64;
                for f in set.faces() {
                    let slot = &mut face_group[f.object][f.face];
                    if *slot == NONE {
                        *slot = gi;
                    } else {
                        overlap += 1;
                    }
                }
                groups.push(Group {
                    key: r.feature_id.clone(),
                    feature_id: Some(r.feature_id.clone()),
                    name: r.name.clone(),
                    protect: Some(r.protect),
                    kind: kind.clone(),
                    hex: PALETTE[di % PALETTE.len()],
                    faces: 0,
                    dropped_degenerate: 0,
                    dropped_duplicate: 0,
                });
                features.push(json!({"feature_id":r.feature_id,"name":r.name,"protect":r.protect,"kind":kind,
                    "status":"resolved","faces_in_feature":set.len(),"faces_shown_in_earlier_feature":overlap,
                    "group":r.feature_id}));
            }
            Resolution::Unresolved { reason } => {
                features.push(json!({"feature_id":r.feature_id,"name":r.name,"protect":r.protect,"kind":kind,
                    "status":"unresolved","reason":reason,"faces_in_feature":0,"group":Value::Null}));
            }
        }
    }
    groups.push(Group {
        key: UNASSIGNED.into(),
        feature_id: None,
        name: "no named feature".into(),
        protect: None,
        kind: None,
        hex: UNASSIGNED_COLOUR,
        faces: 0,
        dropped_degenerate: 0,
        dropped_duplicate: 0,
    });
    let resolve_ms = t.elapsed().as_secs_f64() * 1000.0;

    let t = Instant::now();
    let mut built = build_glb(&asset, &face_group, &mut groups, &binding);
    drop(asset);
    built.groups = groups;
    let build_ms = t.elapsed().as_secs_f64() * 1000.0;

    let t = Instant::now();
    let glb_sha = evidence::digest_bytes(&built.glb);
    write_replacing(&args.output, &built.glb)?;
    let r6 = |v: f64| (v * 1e6).round() / 1e6;
    let group_values: Vec<Value> = built
        .groups
        .iter()
        .map(|g| {
            json!({"group":g.key,"feature_id":g.feature_id,"name":g.name,"protect":g.protect,"kind":g.kind,
                "material":format!("{} {}", g.key, g.name),"hex_srgb":g.hex,"rgba_linear":hex_to_linear(g.hex),
                "faces":g.faces,"dropped_degenerate":g.dropped_degenerate,"dropped_duplicate":g.dropped_duplicate})
        })
        .collect();
    let dropped_degenerate: u64 = built.groups.iter().map(|g| g.dropped_degenerate).sum();
    let dropped_duplicate: u64 = built.groups.iter().map(|g| g.dropped_duplicate).sum();
    let glb_file = args
        .output
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut side = json!({
        "schema":SIDECAR_SCHEMA,
        "viewing_only":true,"manufacturing_artifact":false,"checked":false,"authoritative":false,
        "observation_artifact":false,"pick_source":false,
        "not_claimed":"A picture of this revision for a person. Not a checked export, not an observation, not a pick source; proves nothing about geometry checks or printability.",
        "model":binding,
        "document_path":fs::canonicalize(&args.document).unwrap_or(args.document.clone()),
        "glb":{"file":glb_file,"bytes":built.glb.len(),"sha256":glb_sha},
        "frame":{"glb":"glTF 2.0 Y-up metres: (x, z, -y) of world millimetres / 1000",
            "blender":"After Blender's glTF import: Z-up metres, world mm = Blender coordinate x 1000"},
        "bounds_mm":{"min":built.bounds.0.map(r6),"max":built.bounds.1.map(r6),"tolerance_mm":BOUNDS_TOLERANCE_MM},
        "faces":{"revision":built.faces_in,"written":built.faces_written,
            "dropped_degenerate":dropped_degenerate,"dropped_duplicate":dropped_duplicate},
        "vertices":{"revision":built.vertices_in,"written":built.vertices_written,"weld":"exact float32 bit equality per object"},
        "groups":group_values,
        "features":features,
        "loader":{"path":loader["path"],"sha256":loader["sha256"]},
    });
    let side_bytes = serde_json::to_vec_pretty(&side).expect("sidecar JSON");
    write_replacing(&sidecar, &side_bytes)?;
    let write_ms = t.elapsed().as_secs_f64() * 1000.0;
    let sidecar_sha = evidence::digest_bytes(&side_bytes);
    let absolute_loader = loader["absolute_path"].as_str().unwrap_or(LOADER.path).to_owned();
    // The envelope reserves `schema`; the payload names the sidecar's schema instead.
    side.as_object_mut().expect("sidecar object").remove("schema");
    side["sidecar_schema"] = json!(SIDECAR_SCHEMA);
    side["sidecar"] = json!({"path":sidecar,"sha256":sidecar_sha});
    side["output"] = json!(args.output);
    side["timings_ms"] = json!({"load":r6(load_ms),"resolve_features":r6(resolve_ms),"build_glb":r6(build_ms),
        "write":r6(write_ms),"total":r6(started.elapsed().as_secs_f64() * 1000.0)});
    let sidecar_abs = fs::canonicalize(&sidecar).unwrap_or(sidecar.clone());
    side["blender_python"] = json!(blender_python(&absolute_loader, &sidecar_abs.display().to_string()));
    side["next"] = json!([
        {"argv":["blender","--factory-startup","-b","--python-exit-code","1","--python",absolute_loader,"--","--sidecar",sidecar_abs],
         "effect":"Headless check that the GLB loads with one material per group matching this sidecar (writes nothing)."},
        {"code_field":"blender_python",
         "effect":"Optional. Inspect the open Blender scene before loading this viewing-only collection in its Python console."}]);
    Ok(side)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_sits_beside_the_glb() {
        assert_eq!(sidecar_path(Path::new("/x/y/view-r0003.glb")), PathBuf::from("/x/y/view-r0003.view.json"));
    }

    #[test]
    fn palette_is_linear_and_distinct() {
        let cols: Vec<_> = PALETTE.iter().map(|h| hex_to_linear(h)).collect();
        for (i, a) in cols.iter().enumerate() {
            assert!(a.iter().all(|c| (0.0..=1.0).contains(c)));
            for b in &cols[i + 1..] {
                assert!(a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f64>() > 0.1, "{a:?} {b:?}");
            }
        }
        // sRGB 0x80 is linear 0.2158605.
        assert!((hex_to_linear("#808080")[0] - 0.215861).abs() < 1e-6);
    }
}
