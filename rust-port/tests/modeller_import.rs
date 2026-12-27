//! FM00 integration tests of the public modeller import, store and observe APIs.
//!
//! Every expectation is computed in this file from the authored geometry, or from
//! the documented analytical generator under `tests/fixtures/modeller/`; nothing is
//! read back from the importer and then asserted equal to itself. Authored values
//! are dyadic, so f32 -> f64 and metre -> millimetre conversions are exact.
//!
//! Everything except `retained_corpus_opt_in_imports_hashes_and_reopens` is
//! synthetic. Synthetic success is not evidence about production Meshy assets.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use threedp_rs::modeller::mesh::{
    IDENTITY, ImportLimits, ImportOptions, Matrix4, Mesh, ModelAsset, ModelError,
};
use threedp_rs::modeller::{import, observe, store};

/// One recoverable code for every exhausted import or reopen budget: the agent's
/// recovery is the same (raise the named limit) whichever parser or store tripped.
const BUDGET_CODE: &str = "import_budget_exceeded";
const TOL: f64 = 1e-9;

// ---------------------------------------------------------------- helpers

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("3dp-fmodeller-{tag}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("retained failing test directory: {}", self.0.display());
        } else {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn stl_opts(unit: f64) -> ImportOptions {
    ImportOptions {
        stl_unit_mm: Some(unit),
        ..ImportOptions::default()
    }
}

fn f(p: [f32; 3]) -> [f64; 3] {
    p.map(f64::from)
}

/// glTF metres, +Y up -> canonical right-handed millimetres, +Z up: (x, y, z) -> (x, -z, y).
fn canon(p: [f64; 3]) -> [f64; 3] {
    [1000.0 * p[0], -1000.0 * p[2], 1000.0 * p[1]]
}

fn canon_dir(n: [f64; 3]) -> [f64; 3] {
    [n[0], -n[2], n[1]]
}

fn scale_matrix(s: f64) -> Matrix4 {
    [
        [s, 0.0, 0.0, 0.0],
        [0.0, s, 0.0, 0.0],
        [0.0, 0.0, s, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ]
}

fn flat(m: &Matrix4) -> Vec<f64> {
    m.iter().flatten().copied().collect()
}

fn apply(m: &Matrix4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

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

/// World positions of every triangle-referenced vertex of every object instance,
/// applying the object transform exactly once (never `normalization` again).
fn referenced_world(asset: &ModelAsset) -> Vec<[f64; 3]> {
    let mut out = Vec::new();
    for object in &asset.objects {
        let mesh = &asset.meshes[object.mesh];
        let mut used = vec![false; mesh.positions.len()];
        for triangle in &mesh.triangles {
            for &index in triangle {
                used[index as usize] = true;
            }
        }
        for (index, point) in mesh.positions.iter().enumerate() {
            if used[index] {
                out.push(apply(&object.transform, *point));
            }
        }
    }
    out
}

fn bounds(points: &[[f64; 3]]) -> ([f64; 3], [f64; 3]) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in points {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    (lo, hi)
}

#[track_caller]
fn assert_close(actual: &[f64], expected: &[f64], tol: f64, what: &str) {
    assert_eq!(actual.len(), expected.len(), "{what}: length");
    for (i, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            (a - e).abs() <= tol * e.abs().max(1.0),
            "{what}[{i}]: {a} vs expected {e}"
        );
    }
}

/// Independent world bounds, cross-checked against `observe::bounds`.
#[track_caller]
fn assert_world_bounds(asset: &ModelAsset, lo: [f64; 3], hi: [f64; 3], what: &str) {
    let (actual_lo, actual_hi) = bounds(&referenced_world(asset));
    assert_close(&actual_lo, &lo, TOL, &format!("{what}: world min"));
    assert_close(&actual_hi, &hi, TOL, &format!("{what}: world max"));
    let (observed_lo, observed_hi) = observe::bounds(asset).unwrap();
    assert_close(
        &observed_lo,
        &lo,
        TOL,
        &format!("{what}: observe::bounds min"),
    );
    assert_close(
        &observed_hi,
        &hi,
        TOL,
        &format!("{what}: observe::bounds max"),
    );
}

#[track_caller]
fn assert_world_height(asset: &ModelAsset, height: f64, min_z: f64, what: &str) {
    let (lo, hi) = bounds(&referenced_world(asset));
    assert_close(
        &[hi[2] - lo[2], lo[2]],
        &[height, min_z],
        TOL,
        &format!("{what}: world Z extent, minimum"),
    );
    let (observed_lo, observed_hi) = observe::bounds(asset).unwrap();
    assert_close(
        &observed_lo,
        &lo,
        TOL,
        &format!("{what}: observe::bounds min"),
    );
    assert_close(
        &observed_hi,
        &hi,
        TOL,
        &format!("{what}: observe::bounds max"),
    );
}

/// An invalid input is refused with a located, actionable error.
#[track_caller]
fn assert_invalid(err: &ModelError, code: &str) {
    assert_eq!(err.code, code, "{err:?}");
    assert_eq!(err.exit_code, 2, "{err:?}");
    assert!(
        err.field.as_deref().is_some_and(|f| !f.is_empty()),
        "failure is not located: {err:?}"
    );
    assert!(!err.message.is_empty() && !err.hint.is_empty(), "{err:?}");
}

#[track_caller]
fn assert_budget(err: &ModelError, context: &str) {
    assert_eq!(
        err.code, BUDGET_CODE,
        "{context}: every exhausted budget shares one code; got {err:?}"
    );
    assert_eq!(err.exit_code, 2, "{context}: {err:?}");
    assert!(
        err.field.as_deref().is_some_and(|f| !f.is_empty()),
        "{context}: not located: {err:?}"
    );
}

#[track_caller]
fn assert_nonfinite(err: &ModelError, context: &str) {
    assert_eq!(err.exit_code, 2, "{context}: {err:?}");
    assert!(
        err.field.as_deref().is_some_and(|f| !f.is_empty()),
        "{context}: not located: {err:?}"
    );
    assert!(
        err.message.to_ascii_lowercase().contains("nonfinite"),
        "{context}: {err:?}"
    );
}

/// Import from a real file must fail, leave the source byte-identical, and create nothing beside it.
#[track_caller]
fn load_failure(name: &str, bytes: &[u8], options: &ImportOptions) -> ModelError {
    let scratch = Scratch::new("fail");
    let source = scratch.write(name, bytes);
    let err = import::load_source(&source, options).expect_err("import must fail");
    assert_eq!(
        fs::read(&source).unwrap(),
        bytes,
        "source bytes changed by a failed import"
    );
    let names: Vec<_> = fs::read_dir(&scratch.0)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        names,
        vec![source.file_name().unwrap().to_owned()],
        "failed import left files beside its source"
    );
    err
}

/// Relative path -> SHA-256 (None for directories) of everything under `root`.
fn tree_snapshot(root: &Path) -> BTreeMap<String, Option<String>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Option<String>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if fs::symlink_metadata(&path).unwrap().is_dir() {
                out.insert(relative, None);
                walk(root, &path, out);
            } else {
                out.insert(relative, Some(sha256(&fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

fn total(asset: &ModelAsset, count: impl Fn(&Mesh) -> usize) -> u64 {
    asset.meshes.iter().map(|m| count(m) as u64).sum()
}

/// Publish a new document, reopen it by default and explicit revision, and check
/// status and the preserved source blob. Returns the document and reopened asset.
#[track_caller]
fn publish_and_reopen(
    scratch: &Scratch,
    source: &Path,
    bytes: &[u8],
    format: &str,
    asset: &ModelAsset,
) -> (PathBuf, ModelAsset) {
    let doc = scratch.join(&format!("doc-{}", uuid::Uuid::new_v4()));
    let created = store::create_document(&doc, source, bytes, format, asset).unwrap();
    let reopened = store::load_document(&doc, None, &ImportLimits::default()).unwrap();
    assert!(
        &reopened == asset,
        "reopened document differs from the imported asset"
    );
    let explicit = store::load_document(&doc, Some("r0001"), &ImportLimits::default()).unwrap();
    assert!(
        explicit == reopened,
        "explicit r0001 differs from the current revision"
    );
    let status = store::status(&doc).unwrap();
    for value in [&created, &status] {
        assert_eq!(value["revision"], "r0001", "{value}");
        assert_eq!(value["source"]["format"], format, "{value}");
        assert_eq!(value["source"]["sha256"], sha256(bytes).as_str(), "{value}");
        assert_eq!(
            value["source"]["byte_length"],
            bytes.len() as u64,
            "{value}"
        );
        assert_eq!(
            value["counts"]["meshes"],
            asset.meshes.len() as u64,
            "{value}"
        );
        assert_eq!(
            value["counts"]["vertices"],
            total(asset, |m| m.positions.len()),
            "{value}"
        );
        assert_eq!(
            value["counts"]["triangles"],
            total(asset, |m| m.triangles.len()),
            "{value}"
        );
        assert_eq!(
            value["counts"]["objects"],
            asset.objects.len() as u64,
            "{value}"
        );
        assert_eq!(
            value["counts"]["materials"],
            asset.materials.len() as u64,
            "{value}"
        );
        assert_eq!(
            value["counts"]["textures"],
            asset.textures.len() as u64,
            "{value}"
        );
    }
    // The preserved source is the original bytes under their digest, not a re-encoding.
    assert_eq!(
        fs::read(doc.join("blobs").join(sha256(bytes))).unwrap(),
        bytes
    );
    (doc, reopened)
}

// ---------------------------------------------------------------- STL authoring

type Facet = ([f32; 3], [[f32; 3]; 3]);

fn binary_stl(header: &[u8], facets: &[Facet]) -> Vec<u8> {
    let mut out = vec![0_u8; 80];
    out[..header.len()].copy_from_slice(header);
    out.extend_from_slice(&(facets.len() as u32).to_le_bytes());
    for (normal, corners) in facets {
        for value in normal.iter().chain(corners.iter().flatten()) {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&0_u16.to_le_bytes());
    }
    out
}

/// Mixed plain and exponent notation, as real exporters produce.
fn ascii_stl(name: &str, facets: &[Facet]) -> String {
    let mut text = format!("solid {name}\n");
    for (n, corners) in facets {
        text += &format!(
            "  facet normal {} {} {}\n    outer loop\n",
            n[0], n[1], n[2]
        );
        for c in corners {
            text += &format!("      vertex {:e} {:e} {:e}\n", c[0], c[1], c[2]);
        }
        text += "    endloop\n  endfacet\n";
    }
    text + &format!("endsolid {name}\n")
}

const TA: [f32; 3] = [0.0, 0.0, 0.5];
const TB: [f32; 3] = [2.0, 0.0, 0.5];
const TC: [f32; 3] = [0.0, 1.0, 0.5];
const TD: [f32; 3] = [0.0, 0.0, 2.5];

/// Closed tetrahedron, outward winding; the slanted facet keeps a non-unit normal.
fn tetra() -> Vec<Facet> {
    vec![
        ([0.0, 0.0, -1.0], [TA, TC, TB]),
        ([0.0, -1.0, 0.0], [TA, TB, TD]),
        ([-1.0, 0.0, 0.0], [TA, TD, TC]),
        ([1.0, 2.0, 1.0], [TB, TC, TD]),
    ]
}

#[test]
fn authored_tetra_winding_agrees_with_its_normals() {
    for (normal, [a, b, c]) in tetra() {
        let n = cross(sub(f(b), f(a)), sub(f(c), f(a)));
        assert!(dot(n, f(normal)) > 0.0);
    }
}

// ---------------------------------------------------------------- STL positive

#[test]
fn stl_ascii_and_solid_prefixed_binary_retain_every_corner() {
    let facets = tetra();
    let ascii =
        import::stl::parse_stl(ascii_stl("tetra", &facets).as_bytes(), &stl_opts(1.0)).unwrap();
    // A legal binary header that reads like ASCII STL; exact binary framing must win.
    let header = b"solid tetra\nfacet normal 0 0 1\nouter loop\n";
    let binary = import::stl::parse_stl(&binary_stl(header, &facets), &stl_opts(1.0)).unwrap();
    for (label, asset) in [("ascii", &ascii), ("binary", &binary)] {
        assert_eq!(asset.meshes.len(), 1, "{label}");
        assert_eq!(asset.objects.len(), 1, "{label}");
        let (object, mesh) = (&asset.objects[0], &asset.meshes[0]);
        assert_eq!(object.mesh, 0, "{label}");
        assert_eq!(object.transform, IDENTITY, "{label}");
        assert_eq!(asset.source_to_mm_z_up, IDENTITY, "{label}");
        assert_eq!(asset.normalization, IDENTITY, "{label}");
        assert_eq!(mesh.triangles.len(), 4, "{label}");
        assert_eq!(
            mesh.positions.len(),
            12,
            "{label}: STL corners must not be welded"
        );
        let normals = mesh
            .corner_normals
            .as_ref()
            .expect("STL facet normals are retained");
        for (face, (normal, corners)) in facets.iter().enumerate() {
            for corner in 0..3 {
                let vertex = mesh.triangles[face][corner] as usize;
                assert_eq!(
                    mesh.positions[vertex],
                    f(corners[corner]),
                    "{label} face {face} corner {corner}"
                );
                assert_eq!(
                    normals[3 * face + corner],
                    f(*normal),
                    "{label} face {face} corner {corner}"
                );
            }
        }
        assert_eq!(mesh.face_materials, vec![None; 4], "{label}");
        assert!(
            mesh.corner_uv0.is_none() && mesh.corner_colours.is_none(),
            "{label}"
        );
        assert!(
            asset.materials.is_empty() && asset.textures.is_empty(),
            "{label}"
        );
        assert_world_bounds(asset, [0.0, 0.0, 0.5], [2.0, 1.0, 2.5], label);
    }
    assert_eq!(ascii.objects[0].name, "tetra");
}

#[test]
fn stl_declared_units_convert_positions_but_not_normals() {
    let bytes = binary_stl(b"authored in inches", &tetra());
    let mm = import::stl::parse_stl(&bytes, &stl_opts(1.0)).unwrap();
    let inch = import::stl::parse_stl(&bytes, &stl_opts(25.4)).unwrap();
    assert_world_bounds(&inch, [0.0, 0.0, 12.7], [50.8, 25.4, 63.5], "inch tetra");
    for (a, b) in inch.meshes[0].positions.iter().zip(&mm.meshes[0].positions) {
        assert_close(a, &b.map(|v| v * 25.4), TOL, "inch position");
    }
    assert_eq!(
        inch.meshes[0].corner_normals, mm.meshes[0].corner_normals,
        "normals are directions, not lengths"
    );
    assert_close(
        &flat(&inch.source_to_mm_z_up),
        &flat(&scale_matrix(25.4)),
        TOL,
        "recorded conversion",
    );
    assert_eq!(inch.normalization, IDENTITY);

    // Units are never guessed from numerical size.
    let err = import::stl::parse_stl(&bytes, &ImportOptions::default()).unwrap_err();
    assert_invalid(&err, "missing_stl_units");
    assert_invalid(
        &load_failure("unitless.stl", &bytes, &ImportOptions::default()),
        "missing_stl_units",
    );
    for unit in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_invalid(
            &import::stl::parse_stl(&bytes, &stl_opts(unit)).unwrap_err(),
            "invalid_stl_units",
        );
    }
}

#[test]
fn stl_height_normalization_is_applied_once_and_survives_reopen() {
    let scratch = Scratch::new("stl-height");
    let bytes = binary_stl(b"", &tetra());
    let source = scratch.write("tetra.stl", &bytes);
    let (plain, _, _) = import::load_source(&source, &stl_opts(25.4)).unwrap();
    let options = ImportOptions {
        stl_unit_mm: Some(25.4),
        height_mm: Some(100.0),
        ..ImportOptions::default()
    };
    let (asset, read, format) = import::load_source(&source, &options).unwrap();
    assert_eq!(read, bytes);
    assert_eq!(format, "stl");

    // Visible Z runs 0.5..2.5 in = 12.7..63.5 mm; scaling is about the origin (no grounding).
    let s: f64 = 100.0 / (2.0 * 25.4);
    assert!(
        (s - 1.0).abs() > 0.5,
        "a double application must be detectable"
    );
    assert!(
        asset.meshes == plain.meshes,
        "height normalization must not rewrite mesh data"
    );
    assert_close(
        &flat(&asset.objects[0].transform),
        &flat(&scale_matrix(s)),
        TOL,
        "object transform",
    );
    assert_close(
        &flat(&asset.normalization),
        &flat(&scale_matrix(s)),
        TOL,
        "recorded normalization",
    );
    assert_close(
        &flat(&asset.source_to_mm_z_up),
        &flat(&scale_matrix(25.4)),
        TOL,
        "unit conversion",
    );
    assert_world_height(&asset, 100.0, 12.7 * s, "imported");

    let (_, reopened) = publish_and_reopen(&scratch, &source, &bytes, "stl", &asset);
    assert_world_height(&reopened, 100.0, 12.7 * s, "reopened");

    for height in [0.0, -5.0, f64::NAN, f64::INFINITY] {
        let options = ImportOptions {
            height_mm: Some(height),
            ..stl_opts(1.0)
        };
        let err = import::load_source(&source, &options).unwrap_err();
        assert_eq!(err.exit_code, 2, "height {height}: {err:?}");
    }
}

#[test]
fn stl_finite_damaged_soup_is_inspectable_and_stored_unrepaired() {
    let damaged: Vec<Facet> = vec![
        (
            [0.0, 0.0, 1.0],
            [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        ), // open
        (
            [0.0, 0.0, 1.0],
            [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        ), // duplicate
        (
            [0.0, 0.0, -1.0],
            [[0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0]],
        ), // flipped duplicate
        (
            [0.0, 0.0, 0.0],
            [[2.0, 2.0, 2.0], [2.0, 2.0, 2.0], [2.0, 2.0, 2.0]],
        ), // point, zero normal
        (
            [0.0, 0.0, 1.0],
            [[0.0, 0.0, 3.0], [1.0, 0.0, 3.0], [2.0, 0.0, 3.0]],
        ), // collinear sliver
        (
            [0.0, -1.0, 0.0],
            [[0.0, 0.0, 4.0], [1.0, 0.0, 4.0], [0.0, 0.0, 5.0]],
        ), // three faces
        (
            [0.0, 0.0, 1.0],
            [[0.0, 0.0, 4.0], [1.0, 0.0, 4.0], [0.0, 1.0, 4.0]],
        ), // on one edge:
        (
            [0.0, 0.0, -1.0],
            [[1.0, 0.0, 4.0], [0.0, 0.0, 4.0], [0.0, -1.0, 4.0]],
        ), // non-manifold fin
        (
            [0.0, 0.0, -1.0],
            [[-4096.0, 0.0, 0.0], [4096.0, 0.0, 0.0], [0.0, 4096.0, 0.0]],
        ), // normal disagrees
    ];
    let scratch = Scratch::new("stl-damaged");
    let bytes = binary_stl(b"deliberately damaged finite soup", &damaged);
    let source = scratch.write("damaged.stl", &bytes);
    let (asset, _, _) = import::load_source(&source, &stl_opts(1.0)).unwrap();
    let mesh = &asset.meshes[0];
    assert_eq!(
        mesh.triangles.len(),
        damaged.len(),
        "no face may be removed or merged"
    );
    assert_eq!(
        mesh.positions.len(),
        3 * damaged.len(),
        "no corner may be welded"
    );
    let normals = mesh.corner_normals.as_ref().unwrap();
    for (face, (normal, corners)) in damaged.iter().enumerate() {
        for corner in 0..3 {
            assert_eq!(
                mesh.positions[mesh.triangles[face][corner] as usize],
                f(corners[corner]),
                "face {face}"
            );
            assert_eq!(
                normals[3 * face + corner],
                f(*normal),
                "face {face}: normals are never recomputed"
            );
        }
    }
    assert_world_bounds(
        &asset,
        [-4096.0, -1.0, 0.0],
        [4096.0, 4096.0, 5.0],
        "damaged soup",
    );
    assert!(
        observe::summary(&asset).unwrap().is_object(),
        "damaged geometry must remain inspectable"
    );

    let (_, reopened) = publish_and_reopen(&scratch, &source, &bytes, "stl", &asset);
    assert!(observe::summary(&reopened).unwrap().is_object());
}

// ---------------------------------------------------------------- STL adverse

#[test]
fn stl_invalid_inputs_fail_located_and_leave_the_source_untouched() {
    let good = binary_stl(b"", &tetra());

    // Facet 1, vertex 0, x lies at byte 84 + 50 + 12 = 146.
    let mut nan = good.clone();
    nan[146..150].copy_from_slice(&f32::NAN.to_le_bytes());
    let err = load_failure("nan.stl", &nan, &stl_opts(1.0));
    assert_invalid(&err, "nonfinite_value");
    assert!(
        err.message.contains("146"),
        "the failing byte must be named: {err:?}"
    );
    // Facet 0, vertex 0, z lies at byte 84 + 12 + 8 = 104.
    let mut inf = good.clone();
    inf[104..108].copy_from_slice(&f32::INFINITY.to_le_bytes());
    let err = load_failure("inf.stl", &inf, &stl_opts(1.0));
    assert_invalid(&err, "nonfinite_value");
    assert!(err.message.contains("104"), "{err:?}");
    let ascii_nan = ascii_stl(
        "bad",
        &[(
            [0.0, 0.0, 1.0],
            [[0.0; 3], [f32::NAN, 0.0, 0.0], [0.0, 1.0, 0.0]],
        )],
    );
    assert_nonfinite(
        &load_failure("nan-ascii.stl", ascii_nan.as_bytes(), &stl_opts(1.0)),
        "ascii NaN",
    );
    // Finite in the file, but not representable after the declared unit conversion.
    let huge = binary_stl(
        b"",
        &[(
            [0.0, 0.0, 1.0],
            [[0.0; 3], [f32::MAX, 0.0, 0.0], [0.0, 1.0, 0.0]],
        )],
    );
    assert_nonfinite(
        &import::stl::parse_stl(&huge, &stl_opts(f64::MAX)).unwrap_err(),
        "unit overflow",
    );

    for (name, bytes) in [
        ("truncated.stl", good[..good.len() - 1].to_vec()),
        ("trailing.stl", [good.as_slice(), &[0_u8][..]].concat()),
        ("header-only.stl", good[..83].to_vec()),
        (
            "ascii-truncated.stl",
            ascii_stl("cut", &tetra())
                .replace("endsolid cut\n", "")
                .into_bytes(),
        ),
    ] {
        assert_invalid(&load_failure(name, &bytes, &stl_opts(1.0)), "invalid_stl");
    }

    for (context, limits) in [
        (
            "max_triangles",
            ImportLimits {
                max_triangles: 3,
                ..ImportLimits::default()
            },
        ),
        (
            "max_vertices",
            ImportLimits {
                max_vertices: 11,
                ..ImportLimits::default()
            },
        ),
        (
            "max_source_bytes",
            ImportLimits {
                max_source_bytes: good.len() as u64 - 1,
                ..ImportLimits::default()
            },
        ),
        (
            "max_decoded_bytes",
            ImportLimits {
                max_decoded_bytes: 64,
                ..ImportLimits::default()
            },
        ),
        (
            "max_objects",
            ImportLimits {
                max_objects: 0,
                ..ImportLimits::default()
            },
        ),
    ] {
        let options = ImportOptions {
            limits,
            ..stl_opts(1.0)
        };
        assert_budget(&load_failure("budget.stl", &good, &options), context);
    }

    assert_invalid(
        &load_failure("tetra.obj", &good, &stl_opts(1.0)),
        "unsupported_format",
    );
}

// ---------------------------------------------------------------- GLB authoring

/// Writes a single-buffer GLB. Accessor/view JSON is derived from the bytes it packs.
#[derive(Default)]
struct GlbBuilder {
    bin: Vec<u8>,
    views: Vec<Value>,
    accessors: Vec<Value>,
}

impl GlbBuilder {
    fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        while self.bin.len() % 4 != 0 {
            self.bin.push(0);
        }
        let mut view =
            json!({"buffer": 0, "byteOffset": self.bin.len(), "byteLength": bytes.len()});
        if let Some(target) = target {
            view["target"] = json!(target);
        }
        self.bin.extend_from_slice(bytes);
        self.views.push(view);
        self.views.len() - 1
    }

    fn accessor(&mut self, accessor: Value) -> usize {
        self.accessors.push(accessor);
        self.accessors.len() - 1
    }

    fn floats<const N: usize>(&mut self, values: &[[f32; N]]) -> usize {
        let bytes: Vec<u8> = values
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let view = self.view(&bytes, Some(34962));
        let kind = ["", "SCALAR", "VEC2", "VEC3", "VEC4"][N];
        let mut accessor =
            json!({"bufferView": view, "componentType": 5126, "count": values.len(), "type": kind});
        // glTF requires POSITION bounds; JSON cannot carry nonfinite ones, so omit them then.
        if N == 3 && values.iter().flatten().all(|v| v.is_finite()) {
            let lo: Vec<f64> = (0..N)
                .map(|a| {
                    values
                        .iter()
                        .map(|v| f64::from(v[a]))
                        .fold(f64::INFINITY, f64::min)
                })
                .collect();
            let hi: Vec<f64> = (0..N)
                .map(|a| {
                    values
                        .iter()
                        .map(|v| f64::from(v[a]))
                        .fold(f64::NEG_INFINITY, f64::max)
                })
                .collect();
            accessor["min"] = json!(lo);
            accessor["max"] = json!(hi);
        }
        self.accessor(accessor)
    }

    fn indices_u16(&mut self, values: &[u16]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes, Some(34963));
        self.accessor(json!({"bufferView": view, "componentType": 5123, "count": values.len(), "type": "SCALAR"}))
    }

    fn indices_u32(&mut self, values: &[u32]) -> usize {
        let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let view = self.view(&bytes, Some(34963));
        self.accessor(json!({"bufferView": view, "componentType": 5125, "count": values.len(), "type": "SCALAR"}))
    }

    /// Complete the document, let a test damage it, then encode.
    fn finish_with(self, mut doc: Value, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
        doc["asset"] = json!({"version": "2.0", "generator": "rust-port/tests/modeller_import.rs"});
        doc["buffers"] = json!([{"byteLength": self.bin.len()}]);
        doc["bufferViews"] = Value::Array(self.views);
        doc["accessors"] = Value::Array(self.accessors);
        edit(&mut doc);
        glb_bytes(&serde_json::to_vec(&doc).unwrap(), &self.bin)
    }
}

fn glb_bytes(json_chunk: &[u8], bin_chunk: &[u8]) -> Vec<u8> {
    let mut json_chunk = json_chunk.to_vec();
    while json_chunk.len() % 4 != 0 {
        json_chunk.push(b' ');
    }
    let mut bin_chunk = bin_chunk.to_vec();
    while bin_chunk.len() % 4 != 0 {
        bin_chunk.push(0);
    }
    let total = 12
        + 8
        + json_chunk.len()
        + if bin_chunk.is_empty() {
            0
        } else {
            8 + bin_chunk.len()
        };
    let mut out = Vec::with_capacity(total);
    for word in [
        0x4654_6C67_u32,
        2,
        total as u32,
        json_chunk.len() as u32,
        0x4E4F_534A,
    ] {
        out.extend_from_slice(&word.to_le_bytes());
    }
    out.extend_from_slice(&json_chunk);
    if !bin_chunk.is_empty() {
        for word in [bin_chunk.len() as u32, 0x004E_4942] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        out.extend_from_slice(&bin_chunk);
    }
    out
}

/// 2x2 RGBA: (0,0) red, (1,0) green, (0,1) blue, (1,1) white at alpha 128.
fn checker_png() -> Vec<u8> {
    let pixels: Vec<u8> = [
        [255_u8, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 255, 128],
    ]
    .concat();
    let picture = image::RgbaImage::from_raw(2, 2, pixels).unwrap();
    let mut out = std::io::Cursor::new(Vec::new());
    picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

#[track_caller]
fn assert_checker(bytes: &[u8]) {
    let decoded = image::load_from_memory(bytes).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (2, 2));
    assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 255]);
    assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
    assert_eq!(decoded.get_pixel(1, 1).0, [255, 255, 255, 128]);
}

// Instances: one shared two-triangle mesh placed by TRS, a column-major matrix, and a
// scaled parent with a rotated child.
const TILE: [[f32; 3]; 4] = [
    [0.0, 0.0, 0.0],
    [0.0625, 0.0, 0.0],
    [0.0, 0.125, 0.0],
    [0.0, 0.0, 0.25],
];
const TILE_INDICES: [u16; 6] = [0, 1, 2, 0, 3, 1];

fn instances_glb() -> Vec<u8> {
    let mut b = GlbBuilder::default();
    let position = b.floats(&TILE);
    let indices = b.indices_u16(&TILE_INDICES);
    let h = std::f64::consts::FRAC_1_SQRT_2;
    b.finish_with(
        json!({
            "scene": 0,
            "scenes": [{"nodes": [0, 1, 2]}],
            "nodes": [
                {"name": "A", "mesh": 0, "translation": [0.5, 0.0, 0.0], "scale": [2.0, 2.0, 2.0]},
                {"name": "B", "mesh": 0,
                 "matrix": [1.0, 0.0, 0.0, 0.0, 0.0, 3.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.25, -0.5, 1.0]},
                {"name": "P", "translation": [-1.0, 0.0, 0.0], "scale": [0.5, 0.5, 0.5], "children": [3]},
                {"name": "C", "mesh": 0, "translation": [0.0, 0.5, 0.0], "rotation": [0.0, h, 0.0, h]},
            ],
            "meshes": [{"name": "tile", "primitives": [{"attributes": {"POSITION": position}, "indices": indices}]}],
        }),
        |_| {},
    )
}

/// Hand-derived glTF world placement (metres, Y up) of a tile vertex per instancing node.
fn instance_world(node: &str, [x, y, z]: [f64; 3]) -> [f64; 3] {
    match node {
        "A" => [0.5 + 2.0 * x, 2.0 * y, 2.0 * z],
        // Column-major: diagonal (1, 3, 1), translation (0, 0.25, -0.5).
        "B" => [x, 3.0 * y + 0.25, z - 0.5],
        // Child: +90 deg about Y maps (x, y, z) -> (z, y, -x), then +0.5 Y;
        // parent scales by 0.5 and moves -1 X.
        "C" => [-1.0 + 0.5 * z, 0.5 * y + 0.25, -0.5 * x],
        other => panic!("unexpected instance {other}"),
    }
}

// Seams: a folded strip whose crease duplicates positions with different UVs and normals,
// a vertex-coloured non-indexed triangle, and a material-less u32-indexed triangle.
const SEAM_POS: [[f32; 3]; 8] = [
    [0.0, 0.0, 0.0],
    [0.0625, 0.0, 0.0],
    [0.0625, 0.0625, 0.0],
    [0.0, 0.0625, 0.0],
    [0.0625, 0.0, 0.0],
    [0.0625, 0.0, -0.0625],
    [0.0625, 0.0625, -0.0625],
    [0.0625, 0.0625, 0.0],
];
const SEAM_NRM: [[f32; 3]; 8] = [
    [0.0, 0.0, 1.0],
    [0.0, 0.0, 1.0],
    [0.0, 0.0, 1.0],
    [0.0, 0.0, 1.0],
    [1.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
];
const SEAM_UV: [[f32; 2]; 8] = [
    [0.0, 0.0],
    [0.5, 0.0],
    [0.5, 1.0],
    [0.0, 1.0],
    [0.75, 0.0],
    [1.0, 0.0],
    [1.0, 1.0],
    [0.75, 1.0],
];
const SEAM_IDX: [u16; 12] = [0, 1, 2, 0, 2, 3, 4, 5, 6, 4, 6, 7];
const TRI_POS: [[f32; 3]; 3] = [
    [0.0, 0.0, 0.125],
    [0.0625, 0.0, 0.125],
    [0.0, 0.0625, 0.125],
];
const TRI_RGBA: [[f32; 4]; 3] = [
    [1.0, 0.0, 0.0, 1.0],
    [0.0, 1.0, 0.0, 1.0],
    [0.0, 0.0, 1.0, 0.5],
];
const BARE_POS: [[f32; 3]; 3] = [[0.0, 0.0, 0.25], [0.0625, 0.0, 0.25], [0.0, 0.0625, 0.25]];

fn seam_glb_custom(
    positions: &[[f32; 3]],
    indices: &[u16],
    edit: impl FnOnce(&mut Value),
) -> Vec<u8> {
    let png = checker_png();
    let mut b = GlbBuilder::default();
    let position = b.floats(positions);
    let normal = b.floats(&SEAM_NRM);
    let uv = b.floats(&SEAM_UV);
    let index = b.indices_u16(indices);
    let tri = b.floats(&TRI_POS);
    let rgba = b.floats(&TRI_RGBA);
    let bare = b.floats(&BARE_POS);
    let bare_index = b.indices_u32(&[0, 1, 2]);
    let image = b.view(&png, None);
    b.finish_with(
        json!({
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "Painted", "mesh": 0}],
            "meshes": [{"name": "painted", "primitives": [
                {"attributes": {"POSITION": position, "NORMAL": normal, "TEXCOORD_0": uv}, "indices": index, "material": 0},
                {"attributes": {"POSITION": tri, "COLOR_0": rgba}, "material": 1},
                {"attributes": {"POSITION": bare}, "indices": bare_index},
            ]}],
            "materials": [
                {"name": "painted-texture", "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}, "metallicFactor": 0.0}},
                {"name": "plain-red", "pbrMetallicRoughness": {"baseColorFactor": [0.8, 0.1, 0.1, 1.0]}},
            ],
            "textures": [{"source": 0, "sampler": 0}],
            "samplers": [{"magFilter": 9729, "minFilter": 9987, "wrapS": 10497, "wrapT": 33071}],
            "images": [{"name": "checker", "mimeType": "image/png", "bufferView": image}],
        }),
        edit,
    )
}

fn seam_glb_with(edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    seam_glb_custom(&SEAM_POS, &SEAM_IDX, edit)
}

fn seam_glb() -> Vec<u8> {
    seam_glb_with(|_| {})
}

#[test]
fn authored_seam_strip_winding_agrees_with_its_normals() {
    for tri in SEAM_IDX.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|k| f(SEAM_POS[tri[k] as usize]));
        assert!(dot(cross(sub(b, a), sub(c, a)), f(SEAM_NRM[tri[0] as usize])) > 0.0);
    }
}

// ---------------------------------------------------------------- GLB positive

#[test]
fn glb_instances_share_one_mesh_and_place_each_instance_once() {
    let asset = import::glb::parse_glb(&instances_glb(), &ImportOptions::default()).unwrap();
    assert_eq!(
        asset.meshes.len(),
        1,
        "instances must share the mesh, not duplicate it"
    );
    let mesh = &asset.meshes[0];
    assert_eq!(
        mesh.positions,
        TILE.iter().map(|p| canon(f(*p))).collect::<Vec<_>>(),
        "mesh-local canonical mm"
    );
    assert_eq!(mesh.triangles, [[0, 1, 2], [0, 3, 1]]);
    assert_eq!(
        asset.source_to_mm_z_up,
        [
            [1000.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, -1000.0, 0.0],
            [0.0, 1000.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0]
        ]
    );
    assert_eq!(asset.normalization, IDENTITY);

    let mut names: Vec<&str> = asset.objects.iter().map(|o| o.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["A", "B", "C"],
        "one object per instancing node; the group node has no geometry"
    );
    let mut ids: Vec<&str> = asset.objects.iter().map(|o| o.id.as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3, "object identities are unique");
    for object in &asset.objects {
        assert_eq!(object.mesh, 0);
        for (i, p) in TILE.iter().enumerate() {
            let expected = canon(instance_world(&object.name, f(*p)));
            assert_close(
                &apply(&object.transform, mesh.positions[i]),
                &expected,
                TOL,
                &format!("{} vertex {i}", object.name),
            );
        }
    }
}

#[test]
fn glb_height_normalization_scales_instances_once_through_reopen() {
    let scratch = Scratch::new("glb-height");
    let bytes = instances_glb();
    let source = scratch.write("instances.glb", &bytes);
    let expected: Vec<[f64; 3]> = ["A", "B", "C"]
        .iter()
        .flat_map(|node| TILE.iter().map(move |p| canon(instance_world(node, f(*p)))))
        .collect();
    let (lo, hi) = bounds(&expected);
    assert_eq!((lo[2], hi[2]), (0.0, 625.0), "authored instance heights");

    let (plain, _, _) = import::load_source(&source, &ImportOptions::default()).unwrap();
    assert_world_bounds(&plain, lo, hi, "unnormalized instances");
    let options = ImportOptions {
        height_mm: Some(125.0),
        ..ImportOptions::default()
    };
    let (asset, read, format) = import::load_source(&source, &options).unwrap();
    assert_eq!(read, bytes);
    assert_eq!(format, "glb");

    let s = 125.0 / 625.0;
    assert!(
        asset.meshes == plain.meshes,
        "shared mesh data is not rescaled"
    );
    assert_eq!(asset.source_to_mm_z_up, plain.source_to_mm_z_up);
    assert_close(
        &flat(&asset.normalization),
        &flat(&scale_matrix(s)),
        TOL,
        "recorded normalization",
    );
    assert_eq!(asset.objects.len(), plain.objects.len());
    for (scaled, original) in asset.objects.iter().zip(&plain.objects) {
        assert_eq!(
            (&scaled.id, &scaled.name, scaled.mesh),
            (&original.id, &original.name, original.mesh)
        );
        let expected: Vec<f64> = original
            .transform
            .iter()
            .enumerate()
            .flat_map(|(row, values)| values.iter().map(move |v| if row < 3 { v * s } else { *v }))
            .collect();
        assert_close(
            &flat(&scaled.transform),
            &expected,
            TOL,
            &format!("{} transform", scaled.name),
        );
    }
    assert_world_bounds(
        &asset,
        lo.map(|v| v * s),
        hi.map(|v| v * s),
        "normalized instances",
    );

    let (_, reopened) = publish_and_reopen(&scratch, &source, &bytes, "glb", &asset);
    assert_world_height(&reopened, 125.0, 0.0, "reopened instances");
}

#[test]
fn height_uses_referenced_geometry_and_preserves_a_distant_unused_vertex() {
    // Vertex 4 sits 10 m above the quad and is referenced by no triangle.
    let quad: [[f32; 3]; 5] = [
        [0.0, 0.0, 0.0],
        [0.0625, 0.0, 0.0],
        [0.0625, 0.125, 0.0],
        [0.0, 0.125, 0.0],
        [0.0, 10.0, 0.0],
    ];
    let mut b = GlbBuilder::default();
    let position = b.floats(&quad);
    let indices = b.indices_u16(&[0, 1, 2, 0, 2, 3]);
    let bytes = b.finish_with(
        json!({
            "scene": 0, "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "Quad", "mesh": 0}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": position}, "indices": indices}]}],
        }),
        |_| {},
    );
    let scratch = Scratch::new("glb-unused");
    let source = scratch.write("unused.glb", &bytes);
    let (plain, _, _) = import::load_source(&source, &ImportOptions::default()).unwrap();
    assert_eq!(
        plain.meshes[0].positions.len(),
        5,
        "unused vertices are retained, not compacted"
    );
    assert_eq!(plain.meshes[0].positions[4], [0.0, 0.0, 10_000.0]);
    assert_world_height(&plain, 125.0, 0.0, "visible quad before normalization");

    let options = ImportOptions {
        height_mm: Some(50.0),
        ..ImportOptions::default()
    };
    let (asset, _, _) = import::load_source(&source, &options).unwrap();
    assert_eq!(
        asset.meshes[0].positions[4],
        [0.0, 0.0, 10_000.0],
        "unused vertex preserved unscaled in mesh space"
    );
    assert_close(
        &flat(&asset.normalization),
        &flat(&scale_matrix(50.0 / 125.0)),
        TOL,
        "normalization from visible extent",
    );
    assert_world_height(&asset, 50.0, 0.0, "normalized visible quad");

    let (_, reopened) = publish_and_reopen(&scratch, &source, &bytes, "glb", &asset);
    assert_eq!(reopened.meshes[0].positions[4], [0.0, 0.0, 10_000.0]);
    assert_world_height(&reopened, 50.0, 0.0, "reopened visible quad");
}

#[track_caller]
fn check_seam_asset(asset: &ModelAsset, png: &[u8]) {
    assert_eq!(asset.meshes.len(), 3, "each primitive keeps its own mesh");
    assert_eq!(
        asset.objects.len(),
        3,
        "one object per primitive of the instancing node"
    );
    let mut meshes: Vec<usize> = asset.objects.iter().map(|o| o.mesh).collect();
    meshes.sort_unstable();
    assert_eq!(meshes, [0, 1, 2]);
    for object in &asset.objects {
        assert_eq!(object.name, "Painted");
        assert_close(
            &flat(&object.transform),
            &flat(&IDENTITY),
            TOL,
            "untransformed node",
        );
    }

    let textured = asset
        .meshes
        .iter()
        .find(|m| m.corner_uv0.is_some())
        .expect("textured primitive");
    let coloured = asset
        .meshes
        .iter()
        .find(|m| m.corner_colours.is_some())
        .expect("coloured primitive");
    let bare = asset
        .meshes
        .iter()
        .find(|m| m.face_materials.iter().all(Option::is_none))
        .expect("bare primitive");

    assert_eq!(
        textured.positions,
        SEAM_POS.iter().map(|p| canon(f(*p))).collect::<Vec<_>>(),
        "no welding across the seam"
    );
    assert_eq!(textured.triangles.len(), 4);
    let uv = textured.corner_uv0.as_ref().unwrap();
    let normals = textured.corner_normals.as_ref().expect("normals retained");
    assert_eq!((uv.len(), normals.len()), (12, 12));
    for face in 0..4 {
        for corner in 0..3 {
            let vertex = SEAM_IDX[3 * face + corner] as usize;
            assert_eq!(textured.triangles[face][corner] as usize, vertex);
            // UVs stay in glTF convention (origin at the image's top-left); no flip is applied.
            assert_eq!(
                uv[3 * face + corner],
                SEAM_UV[vertex].map(f64::from),
                "face {face} corner {corner}"
            );
            assert_eq!(
                normals[3 * face + corner],
                canon_dir(f(SEAM_NRM[vertex])),
                "face {face} corner {corner}"
            );
        }
        // Converted winding still agrees with converted normals (the frame change is a rotation).
        let [a, b, c] = textured.triangles[face].map(|v| textured.positions[v as usize]);
        assert!(
            dot(cross(sub(b, a), sub(c, a)), normals[3 * face]) > 0.0,
            "face {face} winding flipped"
        );
    }
    assert_eq!(textured.face_materials, vec![Some(0); 4]);
    assert!(textured.corner_colours.is_none());
    // The crease point carries two UVs and two normals at one position.
    let crease = canon([0.0625, 0.0, 0.0]);
    let mut crease_uv = Vec::new();
    let mut crease_normals = Vec::new();
    for (corner, &vertex) in textured.triangles.iter().flatten().enumerate() {
        if textured.positions[vertex as usize] == crease {
            crease_uv.push(uv[corner]);
            crease_normals.push(normals[corner]);
        }
    }
    crease_uv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    crease_uv.dedup();
    assert_eq!(crease_uv, [[0.5, 0.0], [0.75, 0.0]]);
    assert!(
        crease_normals.contains(&[0.0, -1.0, 0.0]) && crease_normals.contains(&[1.0, 0.0, 0.0])
    );

    assert_eq!(
        coloured.positions,
        TRI_POS.iter().map(|p| canon(f(*p))).collect::<Vec<_>>()
    );
    assert_eq!(
        coloured.triangles,
        [[0, 1, 2]],
        "non-indexed primitive uses sequential corners"
    );
    assert_eq!(
        coloured.corner_colours.as_ref().unwrap(),
        &TRI_RGBA
            .iter()
            .map(|c| c.map(f64::from))
            .collect::<Vec<_>>()
    );
    assert_eq!(coloured.face_materials, [Some(1)]);
    assert!(coloured.corner_uv0.is_none() && coloured.corner_normals.is_none());

    assert_eq!(
        bare.positions,
        BARE_POS.iter().map(|p| canon(f(*p))).collect::<Vec<_>>()
    );
    assert_eq!(bare.triangles, [[0, 1, 2]]);
    assert_eq!(bare.face_materials, [None]);
    assert!(
        bare.corner_uv0.is_none() && bare.corner_colours.is_none() && bare.corner_normals.is_none()
    );

    let names: Vec<&str> = asset.materials.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["painted-texture", "plain-red"]);
    assert_eq!(
        asset.materials[1].definition["pbrMetallicRoughness"]["baseColorFactor"],
        json!([0.8, 0.1, 0.1, 1.0])
    );
    // The material's texture reference must stay resolvable to the stored image.
    let painted = &asset.materials[0].definition;
    let texture = painted["pbrMetallicRoughness"]["baseColorTexture"]["index"]
        .as_u64()
        .expect("texture reference kept");
    let image = painted["_fmodeller_gltf"]["textures"][texture as usize]["source"]
        .as_u64()
        .expect("texture -> image table");
    let stored = &asset.textures[image as usize];
    assert_eq!(asset.textures.len(), 1);
    assert_eq!(
        (stored.name.as_str(), stored.mime_type.as_str()),
        ("checker", "image/png")
    );
    assert_eq!(stored.bytes, png, "encoded texture bytes survive exactly");
    assert_checker(&stored.bytes);
}

#[test]
fn glb_uv_normal_colour_material_and_texture_seams_survive_import_and_reopen() {
    let scratch = Scratch::new("glb-seam");
    let png = checker_png();
    let bytes = seam_glb();
    let source = scratch.write("seam.glb", &bytes);
    let (asset, _, _) = import::load_source(&source, &ImportOptions::default()).unwrap();
    check_seam_asset(&asset, &png);
    let (doc, reopened) = publish_and_reopen(&scratch, &source, &bytes, "glb", &asset);
    check_seam_asset(&reopened, &png);
    assert_eq!(
        fs::read(doc.join("blobs").join(sha256(&png))).unwrap(),
        png,
        "texture blob is the original encoding"
    );
    let status = store::status(&doc).unwrap();
    assert_eq!(status["counts"]["texture_bytes"], png.len() as u64);
}

#[test]
fn glb_strip_and_fan_primitives_keep_consistent_winding() {
    let strip: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [0.0625, 0.0, 0.0],
        [0.0, 0.0625, 0.0],
        [0.0625, 0.0625, 0.0],
    ];
    let fan: [[f32; 3]; 4] = [
        [0.0, 0.0, 0.0],
        [0.0625, 0.0, 0.0],
        [0.0625, 0.0625, 0.0],
        [0.0, 0.0625, 0.0],
    ];
    let mut b = GlbBuilder::default();
    let strip_position = b.floats(&strip);
    let fan_position = b.floats(&fan);
    let bytes = b.finish_with(
        json!({
            "scene": 0, "scenes": [{"nodes": [0]}],
            "nodes": [{"name": "Sheet", "mesh": 0}],
            "meshes": [{"primitives": [
                {"attributes": {"POSITION": strip_position}, "mode": 5},
                {"attributes": {"POSITION": fan_position}, "mode": 6},
            ]}],
        }),
        |_| {},
    );
    let asset = import::glb::parse_glb(&bytes, &ImportOptions::default()).unwrap();
    // Every authored triangle faces glTF +Z, which is canonical -Y.
    let up = canon_dir([0.0, 0.0, 1.0]);
    for (authored, expected_sets) in [
        (strip, [[0, 1, 2], [1, 2, 3]]),
        (fan, [[0, 1, 2], [0, 2, 3]]),
    ] {
        let positions: Vec<[f64; 3]> = authored.iter().map(|p| canon(f(*p))).collect();
        let mesh = asset
            .meshes
            .iter()
            .find(|m| m.positions == positions)
            .expect("primitive mesh");
        assert_eq!(mesh.triangles.len(), 2);
        for (triangle, expected) in mesh.triangles.iter().zip(expected_sets) {
            let mut set = *triangle;
            set.sort_unstable();
            assert_eq!(set, expected);
            let [a, b, c] = triangle.map(|v| mesh.positions[v as usize]);
            let n = cross(sub(b, a), sub(c, a));
            assert!(
                dot(n, up) > 0.0 && n[0] == 0.0 && n[2] == 0.0,
                "triangle {triangle:?} normal {n:?}"
            );
        }
    }
}

#[test]
fn committed_synthetic_uv_seam_fixture_imports_with_analytical_dimensions() {
    // Regenerate with tests/fixtures/modeller/make_uv_seam_instances.py; its docstring
    // states the geometry these expectations are derived from.
    const FIXTURE_SHA256: &str = "184259cb630ec4b31b8fb191707b539e3a96d1121faf620a8a11d9678eff6401";
    const PNG_SHA256: &str = "e9aa41812d69aa8ebbee3fb351fede258f2a159c4a547b3187ee54184dea0b79";
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/modeller/uv-seam-instances.glb");
    let bytes = fs::read(&path).unwrap();
    assert_eq!(
        sha256(&bytes),
        FIXTURE_SHA256,
        "fixture bytes changed; review the generator"
    );
    let (asset, read, format) = import::load_source(&path, &ImportOptions::default()).unwrap();
    assert_eq!(
        (read.as_slice(), format.as_str()),
        (bytes.as_slice(), "glb")
    );

    assert_eq!(asset.meshes.len(), 1);
    let mesh = &asset.meshes[0];
    assert_eq!((mesh.positions.len(), mesh.triangles.len()), (24, 12));
    assert_eq!(mesh.face_materials, vec![Some(0); 12]);
    let mut names: Vec<&str> = asset.objects.iter().map(|o| o.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["cube-origin", "cube-stretched"]);
    assert!(asset.objects.iter().all(|o| o.mesh == 0));
    assert_eq!(asset.materials.len(), 1);
    assert_eq!(asset.materials[0].name, "checker-material");
    assert_eq!(asset.textures.len(), 1);
    assert_eq!(asset.textures[0].name, "checker");
    assert_eq!(sha256(&asset.textures[0].bytes), PNG_SHA256);
    assert_checker(&asset.textures[0].bytes);

    // Face k (+X, -X, +Y, -Y, +Z, -Z) owns corners 6k..6k+6 and UV column [k/8, (k+1)/8].
    let face_normals: [[f64; 3]; 6] = [
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, -1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
    ];
    let uv = mesh.corner_uv0.as_ref().unwrap();
    let normals = mesh.corner_normals.as_ref().unwrap();
    for (triangle_index, triangle) in mesh.triangles.iter().enumerate() {
        let face = triangle_index / 2;
        let normal = canon_dir(face_normals[face]);
        for corner in 0..3 {
            let k = 3 * triangle_index + corner;
            assert_eq!(normals[k], normal, "corner {k}");
            let (u0, u1) = (face as f64 / 8.0, (face + 1) as f64 / 8.0);
            assert!(
                (uv[k][0] == u0 || uv[k][0] == u1) && (uv[k][1] == 0.0 || uv[k][1] == 1.0),
                "corner {k} uv {:?}",
                uv[k]
            );
        }
        let [a, b, c] = triangle.map(|v| mesh.positions[v as usize]);
        assert!(
            dot(cross(sub(b, a), sub(c, a)), normal) > 0.0,
            "triangle {triangle_index} lost outward winding"
        );
    }
    // The cube corner at the origin is split across three faces: three normals, three UVs.
    let mut origin_normals = Vec::new();
    let mut origin_uv = Vec::new();
    for (corner, &vertex) in mesh.triangles.iter().flatten().enumerate() {
        if mesh.positions[vertex as usize] == [0.0, 0.0, 0.0] {
            origin_normals.push(normals[corner]);
            origin_uv.push(uv[corner]);
        }
    }
    origin_normals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    origin_normals.dedup();
    origin_uv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    origin_uv.dedup();
    assert_eq!((origin_normals.len(), origin_uv.len()), (3, 3));

    assert_world_bounds(
        &asset,
        [0.0, -62.5, 0.0],
        [187.5, 0.0, 125.0],
        "fixture instances",
    );

    let scratch = Scratch::new("fixture-height");
    let options = ImportOptions {
        height_mm: Some(250.0),
        ..ImportOptions::default()
    };
    let (tall, _, _) = import::load_source(&path, &options).unwrap();
    assert_world_bounds(
        &tall,
        [0.0, -125.0, 0.0],
        [375.0, 0.0, 250.0],
        "fixture at 250 mm",
    );
    let stretched = tall
        .objects
        .iter()
        .find(|o| o.name == "cube-stretched")
        .unwrap();
    let expected = [
        [2.0, 0.0, 0.0, 250.0],
        [0.0, 2.0, 0.0, 0.0],
        [0.0, 0.0, 4.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    assert_close(
        &flat(&stretched.transform),
        &flat(&expected),
        TOL,
        "stretched instance, normalized once",
    );
    let (_, reopened) = publish_and_reopen(&scratch, &path, &bytes, "glb", &tall);
    assert_world_bounds(
        &reopened,
        [0.0, -125.0, 0.0],
        [375.0, 0.0, 250.0],
        "reopened fixture at 250 mm",
    );
}

// ---------------------------------------------------------------- GLB adverse

#[test]
fn glb_nonfinite_values_fail_located() {
    let mut positions = SEAM_POS;
    positions[2][1] = f32::NAN;
    let bytes = seam_glb_custom(&positions, &SEAM_IDX, |_| {});
    assert_nonfinite(
        &import::glb::parse_glb(&bytes, &ImportOptions::default()).unwrap_err(),
        "NaN POSITION",
    );
    assert_nonfinite(
        &load_failure("nan.glb", &bytes, &ImportOptions::default()),
        "NaN POSITION via file",
    );
    positions[2][1] = f32::INFINITY;
    let bytes = seam_glb_custom(&positions, &SEAM_IDX, |_| {});
    assert_nonfinite(
        &import::glb::parse_glb(&bytes, &ImportOptions::default()).unwrap_err(),
        "infinite POSITION",
    );
    // Finite in the file, but the metre -> millimetre placement overflows.
    let bytes = seam_glb_with(|d| d["nodes"][0]["translation"] = json!([1.0e308, 0.0, 0.0]));
    assert_nonfinite(
        &import::glb::parse_glb(&bytes, &ImportOptions::default()).unwrap_err(),
        "overflowing translation",
    );
}

#[test]
fn glb_truncation_and_framing_errors_are_refused() {
    let bytes = seam_glb();
    for end in 0..bytes.len() {
        let err = import::glb::parse_glb(&bytes[..end], &ImportOptions::default()).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.exit_code),
            ("invalid_glb", 2),
            "prefix {end}: {err:?}"
        );
    }
    assert_invalid(
        &load_failure(
            "truncated.glb",
            &bytes[..bytes.len() - 4],
            &ImportOptions::default(),
        ),
        "invalid_glb",
    );
    let trailing = [bytes.as_slice(), &[0_u8; 4][..]].concat();
    assert_invalid(
        &import::glb::parse_glb(&trailing, &ImportOptions::default()).unwrap_err(),
        "invalid_glb",
    );
    let mut magic = bytes.clone();
    magic[0] = b'X';
    assert_invalid(
        &import::glb::parse_glb(&magic, &ImportOptions::default()).unwrap_err(),
        "invalid_glb",
    );
    let mut version = bytes.clone();
    version[4] = 1;
    assert_invalid(
        &import::glb::parse_glb(&version, &ImportOptions::default()).unwrap_err(),
        "invalid_glb",
    );
}

#[test]
fn glb_required_extension_is_refused_by_name_and_optional_payloads_are_not_dropped() {
    let bytes = seam_glb_with(|d| {
        d["extensionsUsed"] = json!(["KHR_draco_mesh_compression"]);
        d["extensionsRequired"] = json!(["KHR_draco_mesh_compression"]);
    });
    let err = load_failure("draco.glb", &bytes, &ImportOptions::default());
    assert_invalid(&err, "unsupported_glb");
    assert!(
        err.message.contains("KHR_draco_mesh_compression"),
        "the extension must be named: {err:?}"
    );

    let bytes = seam_glb_with(|d| {
        d["extensionsUsed"] = json!(["KHR_materials_emissive_strength"]);
        d["materials"][0]["extensions"] =
            json!({"KHR_materials_emissive_strength": {"emissiveStrength": 4.0}});
    });
    match import::glb::parse_glb(&bytes, &ImportOptions::default()) {
        Ok(asset) => assert_eq!(
            asset.materials[0].definition["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"],
            4.0,
            "an accepted extension payload must be retained"
        ),
        Err(err) => assert_invalid(&err, "unsupported_glb"),
    }
}

#[test]
fn glb_missing_or_external_textures_are_refused() {
    type Edit = fn(&mut Value);
    let cases: [(&str, &str, Edit); 5] = [
        ("material texture index", "texture", |d| {
            d["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"] = json!(3)
        }),
        ("texture image index", "image", |d| {
            d["textures"][0]["source"] = json!(2)
        }),
        ("no images at all", "image", |d| d["images"] = json!([])),
        ("external image file", "uri", |d| {
            d["images"][0] = json!({"name": "checker", "uri": "checker.png"})
        }),
        ("textured primitive without UVs", "uv", |d| {
            d["meshes"][0]["primitives"][0]["attributes"]
                .as_object_mut()
                .unwrap()
                .remove("TEXCOORD_0");
        }),
    ];
    for (context, keyword, edit) in cases {
        let err = load_failure(
            "texture.glb",
            &seam_glb_with(edit),
            &ImportOptions::default(),
        );
        assert!(
            matches!(err.code.as_str(), "invalid_glb" | "unsupported_glb"),
            "{context}: {err:?}"
        );
        assert_eq!(err.exit_code, 2, "{context}: {err:?}");
        assert!(err.field.is_some(), "{context}: not located: {err:?}");
        assert!(
            err.message.to_ascii_lowercase().contains(keyword),
            "{context}: {err:?}"
        );
    }
}

#[test]
fn glb_bad_indices_and_references_are_refused() {
    let mut out_of_range = SEAM_IDX;
    out_of_range[4] = 99;
    let err = import::glb::parse_glb(
        &seam_glb_custom(&SEAM_POS, &out_of_range, |_| {}),
        &ImportOptions::default(),
    )
    .unwrap_err();
    assert_invalid(&err, "invalid_glb");
    assert!(
        err.message.contains("99"),
        "the bad index must be named: {err:?}"
    );
    let err = import::glb::parse_glb(
        &seam_glb_custom(&SEAM_POS, &SEAM_IDX[..11], |_| {}),
        &ImportOptions::default(),
    )
    .unwrap_err();
    assert_invalid(&err, "invalid_glb");

    type Edit = fn(&mut Value);
    let cases: [(&str, Edit); 6] = [
        ("missing index accessor", |d| {
            d["meshes"][0]["primitives"][0]["indices"] = json!(77)
        }),
        ("accessor past its bufferView", |d| {
            d["accessors"][0]["count"] = json!(9)
        }),
        ("node mesh", |d| d["nodes"][0]["mesh"] = json!(7)),
        ("primitive material", |d| {
            d["meshes"][0]["primitives"][1]["material"] = json!(9)
        }),
        ("scene root", |d| d["scenes"][0]["nodes"] = json!([5])),
        ("bufferView past its buffer", |d| {
            d["bufferViews"][0]["byteLength"] = json!(1_000_000)
        }),
    ];
    for (context, edit) in cases {
        let err =
            import::glb::parse_glb(&seam_glb_with(edit), &ImportOptions::default()).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.exit_code),
            ("invalid_glb", 2),
            "{context}: {err:?}"
        );
        assert!(err.field.is_some(), "{context}: not located: {err:?}");
    }
}

#[test]
fn glb_every_budget_is_enforced_with_one_recoverable_code() {
    let bytes = seam_glb();
    let png_len = checker_png().len() as u64;
    // The seam asset stores 14 vertices, 6 triangles, 3 objects and one texture.
    let cases = [
        (
            "max_source_bytes",
            ImportLimits {
                max_source_bytes: bytes.len() as u64 - 1,
                ..ImportLimits::default()
            },
        ),
        (
            "max_decoded_bytes",
            ImportLimits {
                max_decoded_bytes: 1024,
                ..ImportLimits::default()
            },
        ),
        (
            "max_vertices",
            ImportLimits {
                max_vertices: 13,
                ..ImportLimits::default()
            },
        ),
        (
            "max_triangles",
            ImportLimits {
                max_triangles: 5,
                ..ImportLimits::default()
            },
        ),
        (
            "max_objects",
            ImportLimits {
                max_objects: 2,
                ..ImportLimits::default()
            },
        ),
        (
            "max_texture_bytes",
            ImportLimits {
                max_texture_bytes: png_len - 1,
                ..ImportLimits::default()
            },
        ),
    ];
    for (context, limits) in cases {
        let options = ImportOptions {
            limits,
            ..ImportOptions::default()
        };
        assert_budget(
            &import::glb::parse_glb(&bytes, &options).unwrap_err(),
            context,
        );
    }
    let options = ImportOptions {
        limits: ImportLimits {
            max_triangles: 5,
            ..ImportLimits::default()
        },
        ..ImportOptions::default()
    };
    assert_budget(
        &load_failure("budget.glb", &bytes, &options),
        "max_triangles via file",
    );
}

// ---------------------------------------------------------------- store

#[test]
fn store_never_overwrites_an_existing_destination() {
    let scratch = Scratch::new("store-no-overwrite");
    let first_bytes = binary_stl(b"", &tetra());
    let source = scratch.write("first.stl", &first_bytes);
    let (first, _, _) = import::load_source(&source, &stl_opts(1.0)).unwrap();
    let second_bytes = binary_stl(b"", &tetra()[..2]);
    let second = import::stl::parse_stl(&second_bytes, &stl_opts(1.0)).unwrap();

    let doc = scratch.join("doc");
    store::create_document(&doc, &source, &first_bytes, "stl", &first).unwrap();
    let before = tree_snapshot(&doc);
    let err = store::create_document(&doc, &source, &second_bytes, "stl", &second).unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.exit_code),
        ("model_document_exists", 5),
        "{err:?}"
    );
    assert_eq!(tree_snapshot(&doc), before, "existing document changed");
    assert!(store::load_document(&doc, None, &ImportLimits::default()).unwrap() == first);

    let empty = scratch.join("empty-residue");
    fs::create_dir(&empty).unwrap();
    let err = store::create_document(&empty, &source, &first_bytes, "stl", &first).unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.exit_code),
        ("model_document_exists", 5),
        "{err:?}"
    );
    assert_eq!(fs::read_dir(&empty).unwrap().count(), 0);

    let file = scratch.write("a-file", b"keep me");
    let err = store::create_document(&file, &source, &first_bytes, "stl", &first).unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.exit_code),
        ("model_document_exists", 5),
        "{err:?}"
    );
    assert_eq!(fs::read(&file).unwrap(), b"keep me");

    #[cfg(unix)]
    {
        let link = scratch.join("dangling-link");
        std::os::unix::fs::symlink(scratch.join("link-target"), &link).unwrap();
        let err = store::create_document(&link, &source, &first_bytes, "stl", &first).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.exit_code),
            ("model_document_exists", 5),
            "{err:?}"
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            !scratch.join("link-target").exists(),
            "publication followed a symlink"
        );
    }

    let residue: Vec<_> = fs::read_dir(&scratch.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".fmodeller-"))
        .collect();
    assert!(
        residue.is_empty(),
        "staging residue left behind: {residue:?}"
    );
    assert_eq!(fs::read(&source).unwrap(), first_bytes);
}

/// Copy the document, apply a tamper, and return (load error, status error).
fn tampered(
    scratch: &Scratch,
    doc: &Path,
    name: &str,
    tamper: impl FnOnce(&Path),
) -> (ModelError, ModelError) {
    let copy = scratch.join(name);
    copy_tree(doc, &copy);
    tamper(&copy);
    let load = store::load_document(&copy, None, &ImportLimits::default())
        .expect_err("tampered document loaded");
    let status = store::status(&copy).expect_err("tampered document reported healthy");
    (load, status)
}

/// Rewrite a file by replacement, so read-only published files can still be tampered with.
fn rewrite(path: &Path, edit: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = fs::read(path).unwrap();
    edit(&mut bytes);
    fs::remove_file(path).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn store_detects_tampering_of_every_referenced_file() {
    let scratch = Scratch::new("store-tamper");
    let bytes = seam_glb();
    let source = scratch.write("seam.glb", &bytes);
    let (asset, _, _) = import::load_source(&source, &ImportOptions::default()).unwrap();
    let (doc, _) = publish_and_reopen(&scratch, &source, &bytes, "glb", &asset);
    let record: Value =
        serde_json::from_slice(&fs::read(doc.join("revisions/r0001/record.json")).unwrap())
            .unwrap();
    let textured = record["meshes"]
        .as_array()
        .unwrap()
        .iter()
        .position(|m| !m["corner_uv0"].is_null())
        .expect("stored UV buffer");
    let blob = |pointer: &str| {
        record
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{pointer}"))
            .to_owned()
    };
    let positions = blob(&format!("/meshes/{textured}/positions/path"));
    let triangles = blob(&format!("/meshes/{textured}/triangles/path"));
    let uv = blob(&format!("/meshes/{textured}/corner_uv0/path"));
    let source_blob = blob("/source/blob/path");
    let texture = blob("/textures/0/blob/path");
    assert_eq!(source_blob, format!("blobs/{}", sha256(&bytes)));

    let changed = [
        ("flip-position", positions.clone(), 0),
        ("truncate-triangles", triangles.clone(), 1),
        ("grow-source", source_blob.clone(), 2),
        ("flip-uv", uv.clone(), 0),
        ("delete-texture", texture.clone(), 3),
    ];
    for (name, relative, mode) in changed {
        let (load, status) = tampered(&scratch, &doc, name, |root| {
            let path = root.join(&relative);
            match mode {
                0 => rewrite(&path, |b| b[0] ^= 0x01),
                1 => rewrite(&path, |b| b.truncate(b.len() - 4)),
                2 => rewrite(&path, |b| b.push(0)),
                _ => fs::remove_file(&path).unwrap(),
            }
        });
        for err in [&load, &status] {
            assert_eq!(
                (err.code.as_str(), err.exit_code),
                ("model_artifact_changed", 5),
                "{name}: {err:?}"
            );
        }
    }

    let (load, status) = tampered(&scratch, &doc, "edit-record", |root| {
        rewrite(&root.join("revisions/r0001/record.json"), |b| {
            let at = b
                .windows(7)
                .position(|w| w == b"Painted")
                .expect("object name in record");
            b[at + 6] = b'x';
        })
    });
    for err in [&load, &status] {
        assert_eq!(
            (err.code.as_str(), err.exit_code),
            ("model_artifact_changed", 5),
            "edit-record: {err:?}"
        );
    }

    let (load, status) = tampered(&scratch, &doc, "dangling-head", |root| {
        rewrite(&root.join("model.json"), |b| {
            let mut head: Value = serde_json::from_slice(b).unwrap();
            head["current_revision"] = json!("r0002");
            *b = serde_json::to_vec(&head).unwrap();
        })
    });
    for err in [&load, &status] {
        assert_eq!(
            (err.code.as_str(), err.exit_code),
            ("model_document_invalid", 1),
            "dangling-head: {err:?}"
        );
    }

    #[cfg(unix)]
    {
        let (load, status) = tampered(&scratch, &doc, "symlinked-blob", |root| {
            let path = root.join(&positions);
            let outside = root.with_extension("outside-positions");
            fs::copy(&path, &outside).unwrap();
            fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&outside, &path).unwrap();
        });
        for err in [&load, &status] {
            assert_eq!(
                (err.code.as_str(), err.exit_code),
                ("model_document_invalid", 1),
                "symlinked blob: {err:?}"
            );
        }
    }

    // The untouched original still opens after all of the above.
    assert!(store::load_document(&doc, None, &ImportLimits::default()).unwrap() == asset);
    let err = store::load_document(&doc, Some("r0002"), &ImportLimits::default()).unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.exit_code),
        ("model_store_input", 2),
        "{err:?}"
    );
    let err = store::load_document(&doc, Some("../r0001"), &ImportLimits::default()).unwrap_err();
    assert_eq!(err.exit_code, 2, "{err:?}");
}

#[test]
fn store_reopen_enforces_the_callers_limits() {
    let scratch = Scratch::new("store-limits");
    let bytes = seam_glb();
    let source = scratch.write("seam.glb", &bytes);
    let (asset, _, _) = import::load_source(&source, &ImportOptions::default()).unwrap();
    let (doc, _) = publish_and_reopen(&scratch, &source, &bytes, "glb", &asset);
    let png_len = checker_png().len() as u64;
    for (context, limits) in [
        (
            "max_triangles",
            ImportLimits {
                max_triangles: 5,
                ..ImportLimits::default()
            },
        ),
        (
            "max_vertices",
            ImportLimits {
                max_vertices: 13,
                ..ImportLimits::default()
            },
        ),
        (
            "max_texture_bytes",
            ImportLimits {
                max_texture_bytes: png_len - 1,
                ..ImportLimits::default()
            },
        ),
        (
            "max_source_bytes",
            ImportLimits {
                max_source_bytes: bytes.len() as u64 - 1,
                ..ImportLimits::default()
            },
        ),
        (
            "max_decoded_bytes",
            ImportLimits {
                max_decoded_bytes: 64,
                ..ImportLimits::default()
            },
        ),
    ] {
        assert_budget(
            &store::load_document(&doc, None, &limits).unwrap_err(),
            context,
        );
    }
}

// ---------------------------------------------------------------- retained corpus (opt-in)

/// Opt-in production evidence. Set FMODELLER_CORPUS_ROOT to the checkout containing
/// `jobs/`, and FMODELLER_CORPUS_OUT to an existing empty directory with ~2 GB free.
/// Each source is hash-checked against docs/fmodeller/README.md before import. The
/// print STLs are declared millimetres by their job context (not inferred from size).
#[cfg(threedp_private_regressions)]
include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/modeller-import-regression.rs"));
