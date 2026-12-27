//! Compiled-CLI FM02 regressions for selection, feature revisions and highlights.
//! Contract: STATE/fm02/root/{API.md, cli.rs, selection_requests.rs}, Sol3 select_store/feature,
//! Sol1 selection_view, Opus1 select Query. Expected membership is hand-derived from the fixture:
//!   one STL soup, object 0 / mesh 0, 24 facets written in this order:
//!     base  box [0,20]x[0,20]x[0,2]   -> faces 0..11 (its +Z top pair = faces 2,3)
//!     tower box [5,15]x[5,15]x[10,30] -> faces 12..23 (its +Z top pair = faces 14,15)
//!   box facet order: -Z(0,1) +Z(2,3) -Y(4,5) +Y(6,7) -X(8,9) +X(10,11), outward CCW.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fm-selection-cli-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(fs::canonicalize(&p).unwrap())
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    fn write(&self, name: &str, v: &Value) -> String {
        fs::write(self.0.join(name), serde_json::to_vec_pretty(v).unwrap()).unwrap();
        self.path(name)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// Run the real binary once. Every exit carries the 3dp/1 envelope; non-zero exits carry an
/// error object and recovery.
fn run(args: &[&str]) -> (i32, Value, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: stdout={} stderr={stderr}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    assert_eq!(body["schema"], "3dp/1", "{body}");
    assert!(body.get("errors").is_none());
    let code = out.status.code().unwrap();
    if code != 0 {
        assert!(body["error"].is_object(), "{body}");
        assert!(
            body["recovery"].as_array().is_some_and(|r| !r.is_empty()),
            "{body}"
        );
    }
    (code, body, stderr)
}

fn refused(r: (i32, Value, String), exit: i32, code: &str, field: Option<&str>) {
    let (c, body, err) = r;
    assert_eq!(c, exit, "{body} {err}");
    assert_eq!(body["error"]["code"], code, "{body}");
    if let Some(f) = field {
        assert_eq!(body["error"]["field"], f, "{body}");
    }
}

fn corner(lo: [f64; 3], hi: [f64; 3], i: usize) -> [f64; 3] {
    [0, 1, 2].map(|k| if i >> k & 1 == 1 { hi[k] } else { lo[k] })
}
const BOX: [[usize; 3]; 12] = [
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
fn stl() -> String {
    let mut s = String::from("solid parts\n");
    for (lo, hi) in [
        ([0.0, 0.0, 0.0], [20.0, 20.0, 2.0]),
        ([5.0, 5.0, 10.0], [15.0, 15.0, 30.0]),
    ] {
        for t in BOX {
            s += "facet normal 0 0 0\nouter loop\n";
            for i in t {
                let p = corner(lo, hi, i);
                s += &format!("vertex {} {} {}\n", p[0], p[1], p[2]);
            }
            s += "endloop\nendfacet\n";
        }
    }
    s + "endsolid parts\n"
}

/// Independent membership digest: domain, N as u64le, then (object, mesh, face) u64le triples.
fn membership_sha256(faces: &[u64]) -> String {
    let mut h = Sha256::new();
    h.update(b"3dp/face-set/1\0");
    h.update((faces.len() as u64).to_le_bytes());
    for &f in faces {
        for v in [0u64, 0, f] {
            h.update(v.to_le_bytes());
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn import(s: &Scratch) -> (String, Value) {
    fs::write(s.0.join("parts.stl"), stl()).unwrap();
    let doc = s.path("doc");
    let (code, body, err) = run(&[
        "model",
        "import",
        "--source",
        &s.path("parts.stl"),
        "--stl-unit-mm",
        "1",
        "--document",
        &doc,
    ]);
    assert_eq!(code, 0, "{body} {err}");
    let r = &body["document"];
    (
        doc,
        json!({"document_id": r["document_id"], "revision": r["revision"], "revision_sha256": r["revision_sha256"]}),
    )
}

/// Every file under the document with its bytes, to prove refusals add or change nothing.
/// `.model.lock` is excluded: it is the store's advisory writer lock, not document content.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n == ".model.lock") {
                continue;
            } else {
                out.insert(
                    p.strip_prefix(dir).unwrap().to_string_lossy().into_owned(),
                    fs::read(&p).unwrap(),
                );
            }
        }
    }
    out
}

fn base_query() -> Value {
    json!({"kind": "bounds", "frame": "world", "lo_mm": [-1.0, -1.0, -1.0], "hi_mm": [21.0, 21.0, 3.0],
           "rule": "all_corners"})
}

fn faces_of(page: &Value) -> Vec<u64> {
    page["page"]["faces"]
        .as_array()
        .unwrap_or_else(|| panic!("no page faces: {page}"))
        .iter()
        .map(|f| {
            assert_eq!(
                (f["object"].as_u64(), f["mesh"].as_u64()),
                (Some(0), Some(0)),
                "{f}"
            );
            f["face"].as_u64().unwrap()
        })
        .collect()
}

#[test]
fn bounds_selection_pages_names_protects_and_publishes_a_semantic_revision() {
    let s = Scratch::new();
    let (doc, r1) = import(&s);
    let docp = Path::new(&doc);

    // Exact bounds selection: the base box (faces 0..11) and nothing of the tower (z >= 10).
    let req = s.write(
        "select.json",
        &json!({"schema": "3dp/model-selection-request/1", "model": r1, "query": base_query()}),
    );
    let (code, body, err) = run(&["model", "select", "--document", &doc, "--request", &req]);
    assert_eq!(code, 0, "{body} {err}");
    let base: Vec<u64> = (0..12).collect();
    let reference = body["selection"].clone();
    assert_eq!(reference["model"], r1);
    assert_eq!(reference["membership_sha256"], membership_sha256(&base));
    let report = &body["report"];
    assert_eq!(report["faces"], 12);
    assert!(
        (report["area_mm2"].as_f64().unwrap() - 960.0).abs() < 1e-9,
        "{report}"
    );
    assert_eq!(
        report["bounds_mm"],
        json!([[0.0, 0.0, 0.0], [20.0, 20.0, 2.0]])
    );
    assert_eq!(
        report["components"], 1,
        "exact-position soup forms one closed shell: {report}"
    );
    assert_eq!(report["boundary_edges"], 0, "{report}");
    assert!(
        body.to_string().len() < 64 * 1024,
        "compact result must not inline membership"
    );
    let id = reference["id"].as_str().unwrap().to_owned();
    assert!(docp.join(format!("selections/{id}.json")).is_file());

    // Compact paginated reopen through the store.
    let (code, p1, err) = run(&[
        "model",
        "select",
        "--document",
        &doc,
        "--selection",
        &id,
        "--offset",
        "0",
        "--limit",
        "5",
    ]);
    assert_eq!(code, 0, "{p1} {err}");
    assert_eq!(p1["selection"], reference);
    assert_eq!(faces_of(&p1), vec![0, 1, 2, 3, 4]);
    assert_eq!(
        (
            p1["page"]["total"].as_u64(),
            p1["page"]["next_offset"].as_u64()
        ),
        (Some(12), Some(5))
    );
    let (_, p3, _) = run(&[
        "model",
        "select",
        "--document",
        &doc,
        "--selection",
        &id,
        "--offset",
        "10",
        "--limit",
        "5",
    ]);
    assert_eq!(faces_of(&p3), vec![10, 11]);
    assert!(p3["page"]["next_offset"].is_null());
    let (code, _, _) = run(&[
        "model",
        "select",
        "--document",
        &doc,
        "--selection",
        &id,
        "--limit",
        "0",
    ]);
    assert_eq!(code, 2);

    // Name and protect it: a NEW semantic revision with unchanged geometry and blobs.
    let before = snapshot(docp);
    let freq = s.write(
        "feature.json",
        &json!({"schema": "3dp/model-feature-request/1", "expected_parent": r1,
        "declaration": {"name": "base", "selections": [id], "protect": true, "kind": "base"}}),
    );
    let (code, fb, err) = run(&["model", "feature", "--document", &doc, "--request", &freq]);
    assert_eq!(code, 0, "{fb} {err}");
    let r2 = fb["model"].clone();
    assert_eq!(r2["document_id"], r1["document_id"]);
    assert_ne!(r2["revision"], r1["revision"]);
    assert_ne!(r2["revision_sha256"], r1["revision_sha256"]);
    let (_, st, _) = run(&["model", "status", "--document", &doc]);
    assert_eq!(
        (
            &st["document"]["revision"],
            &st["document"]["revision_sha256"]
        ),
        (&r2["revision"], &r2["revision_sha256"])
    );
    let after = snapshot(docp);
    for (path, bytes) in &before {
        if path != "model.json" {
            assert_eq!(after.get(path), Some(bytes), "{path} changed or vanished");
        }
    }
    let added: Vec<&String> = after.keys().filter(|p| !before.contains_key(*p)).collect();
    assert!(
        added.iter().all(|p| p.starts_with("revisions/")),
        "only a revision record may be added: {added:?}"
    );
    let rec = |rev: &Value| -> Value {
        let path = docp.join(format!("revisions/{}/record.json", rev.as_str().unwrap()));
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    let (old, new) = (rec(&r1["revision"]), rec(&r2["revision"]));
    for key in [
        "source",
        "meshes",
        "objects",
        "materials",
        "textures",
        "source_to_mm_z_up",
        "normalization",
    ] {
        assert_eq!(old[key], new[key], "{key} must be shared, not re-encoded");
    }
    assert_eq!(new["parent"], r1);

    // Feature lookup on the new head and absence on the old revision.
    let (code, fl, err) = run(&["model", "feature", "--document", &doc, "--name", "base"]);
    assert_eq!(code, 0, "{fl} {err}");
    assert_eq!(fl["total"], 1);
    let f = &fl["features"][0];
    assert_eq!(
        (&f["name"], &f["protect"], &f["kind"]),
        (&json!("base"), &json!(true), &json!("base"))
    );
    assert_eq!(f["selections"][0], reference);
    assert_eq!(
        (&f["carry"][0]["source"], &f["carry"][0]["parent"]),
        (&r1, &r1)
    );
    let (_, old_features, _) = run(&[
        "model",
        "feature",
        "--document",
        &doc,
        "--revision",
        "r0001",
    ]);
    assert_eq!(old_features["total"], 0);

    // Wrong/stale parent and duplicate name publish nothing.
    let settled = snapshot(docp);
    refused(
        run(&["model", "feature", "--document", &doc, "--request", &freq]),
        5,
        "model_parent_conflict",
        None,
    );
    let dup = s.write(
        "dup.json",
        &json!({"schema": "3dp/model-feature-request/1", "expected_parent": r2,
        "declaration": {"name": "base", "selections": [id], "protect": false}}),
    );
    refused(
        run(&["model", "feature", "--document", &doc, "--request", &dup]),
        2,
        "feature_invalid",
        Some("name"),
    );
    assert_eq!(
        snapshot(docp),
        settled,
        "a refused feature changed the document"
    );
}

#[test]
fn stale_bindings_typos_and_incompatible_flags_refuse_without_new_records() {
    let s = Scratch::new();
    let (doc, r1) = import(&s);
    let docp = Path::new(&doc);
    let initial = snapshot(docp);
    let stale = json!({"document_id": r1["document_id"], "revision": "r0001", "revision_sha256": "0".repeat(64)});
    let req = |name: &str, v: Value| s.write(name, &v);

    // Stale model digest, and a CLI revision contradicting the request.
    let stale_req = req(
        "stale.json",
        json!({"schema": "3dp/model-selection-request/1", "model": stale, "query": base_query()}),
    );
    refused(
        run(&[
            "model",
            "select",
            "--document",
            &doc,
            "--request",
            &stale_req,
        ]),
        5,
        "selection_conflict",
        Some("model"),
    );
    let ok = req(
        "ok.json",
        json!({"schema": "3dp/model-selection-request/1", "model": r1, "query": base_query()}),
    );
    refused(
        run(&[
            "model",
            "select",
            "--document",
            &doc,
            "--revision",
            "r0002",
            "--request",
            &ok,
        ]),
        5,
        "selection_conflict",
        Some("revision"),
    );

    // Unknown fields at every level are refused by name, never ignored.
    for (name, v) in [
        (
            "typo-top.json",
            json!({"schema": "3dp/model-selection-request/1", "model": r1, "querry": base_query()}),
        ),
        (
            "typo-query.json",
            json!({"schema": "3dp/model-selection-request/1", "model": r1,
            "query": {"kind": "bounds", "frame": "world", "lo": [0, 0, 0], "hi_mm": [1, 1, 1], "rule": "all_corners"}}),
        ),
        (
            "typo-options.json",
            json!({"schema": "3dp/model-selection-request/1", "model": r1, "query": base_query(),
            "options": {"limits": {"max_face": 1}}}),
        ),
    ] {
        refused(
            run(&[
                "model",
                "select",
                "--document",
                &doc,
                "--request",
                &req(name, v),
            ]),
            2,
            "invalid_model_request",
            None,
        );
    }
    let bad_feature = req(
        "typo-feature.json",
        json!({"schema": "3dp/model-feature-request/1", "expected_parent": r1,
        "declarations": {"name": "base", "selections": [], "protect": true}}),
    );
    refused(
        run(&[
            "model",
            "feature",
            "--document",
            &doc,
            "--request",
            &bad_feature,
        ]),
        2,
        "invalid_model_request",
        None,
    );
    let wrong_schema = req(
        "schema.json",
        json!({"schema": "3dp/model-selection-request/2", "model": r1, "query": base_query()}),
    );
    refused(
        run(&[
            "model",
            "select",
            "--document",
            &doc,
            "--request",
            &wrong_schema,
        ]),
        2,
        "invalid_model_request",
        Some("schema"),
    );

    // Incompatible CLI flags are argument errors (exit 2) before any work.
    let (d, o) = (doc.as_str(), ok.as_str());
    for args in [
        vec![
            "model",
            "select",
            "--document",
            d,
            "--request",
            o,
            "--selection",
            "s0001",
        ],
        vec!["model", "select", "--document", d, "--offset", "3"],
        vec!["model", "select", "--document", d],
        vec![
            "model",
            "select",
            "--document",
            d,
            "--revision",
            "r0001",
            "--selection",
            "s0001",
        ],
        vec![
            "model",
            "feature",
            "--document",
            d,
            "--request",
            o,
            "--name",
            "base",
        ],
    ] {
        let (code, body, _) = run(&args);
        assert_eq!(code, 2, "{args:?}: {body}");
    }
    assert_eq!(
        snapshot(docp),
        initial,
        "a refused selection or feature request changed the document"
    );
}

#[cfg(feature = "model-render")]
mod render {
    //! Mandatory with model-render: an actual saved neutral view, polygon selections and a
    //! highlight. Setup failures fail the test; there is no skip.
    use super::*;

    /// Straight-down orthographic view of x,y in [-10,30]: pixel (c,r) centre = world (c-9.5, 29.5-r).
    fn camera() -> Value {
        json!({"eye_mm": [10.0, 10.0, 100.0], "target_mm": [10.0, 10.0, 0.0], "up": [0.0, 1.0, 0.0],
               "projection": {"kind": "orthographic", "width_mm": 40.0}, "near_mm": 1.0, "far_mm": 200.0,
               "width": 40, "height": 40, "clip_planes": []})
    }

    fn polygon_request(
        r1: &Value,
        obs: &str,
        sha: &str,
        png: &str,
        polygon: Value,
        mode: &str,
    ) -> Value {
        json!({"schema": "3dp/model-view-polygon-request/1", "observation": obs, "manifest_sha256": sha, "model": r1,
               "view": "top", "image": {"path": png, "width": 40, "height": 40, "pixel_origin": "top_left",
               "image_to_render": [[1, 0, 0], [0, 1, 0], [0, 0, 1]]}, "polygon": polygon, "mode": mode})
    }

    #[test]
    fn saved_view_polygons_select_visible_faces_and_highlight_them() {
        let s = Scratch::new();
        let (doc, r1) = import(&s);
        let obs = s.path("obs");
        let oreq = s.write("observe.json", &json!({"schema": "3dp/model-observe-request/1",
            "views": [{"id": "top", "mode": "neutral", "camera": {"type": "exact", "camera": camera()}}]}));
        let (code, ob, err) = run(&[
            "model",
            "observe",
            "--document",
            &doc,
            "--request",
            &oreq,
            "--output",
            &obs,
        ]);
        assert_eq!(code, 0, "saved view setup must succeed: {ob} {err}");
        let sha = ob["manifest_sha256"].as_str().unwrap().to_owned();
        let png = ob["views"][0]["image"].as_str().unwrap().to_owned();

        // Centroid mode over the tower top (world x,y in [5,15] -> pixels [15,25]). Its two top
        // faces have centroids strictly inside and visible. The base faces' centroids under the
        // tower are occluded, and tower side centroids lie exactly on the polygon boundary.
        let tower = json!([[15.0, 15.0], [25.0, 15.0], [25.0, 25.0], [15.0, 25.0]]);
        let sel = s.write("tower.json", &json!({"schema": "3dp/model-selection-request/1", "model": r1,
            "bindings": {"poly": {"kind": "view_polygon", "request": polygon_request(&r1, &obs, &sha, &png, tower, "centroid_visible")}},
            "query": {"kind": "bound", "name": "poly"},
            "highlight": {"observation": obs, "manifest_sha256": sha, "view": "top",
                "image": {"path": png, "width": 40, "height": 40, "pixel_origin": "top_left",
                          "image_to_render": [[1, 0, 0], [0, 1, 0], [0, 0, 1]]}}}));
        let (code, tb, err) = run(&["model", "select", "--document", &doc, "--request", &sel]);
        assert_eq!(code, 0, "{tb} {err}");
        assert_eq!(
            tb["selection"]["membership_sha256"],
            membership_sha256(&[14, 15]),
            "{}",
            tb["report"]
        );

        // The highlight is hash-bound, bound to this membership and model, and tints exactly the
        // 10x10 tower-top pixels while leaving the visible base unchanged.
        let h = &tb["highlight"];
        let hpng = fs::read(h["path"].as_str().unwrap()).unwrap();
        let digest: String = Sha256::digest(&hpng)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(h["sha256"].as_str(), Some(digest.as_str()));
        let m = &h["metadata"];
        assert_eq!(
            (&m["membership_sha256"], &m["model"]),
            (&tb["selection"]["membership_sha256"], &r1)
        );
        assert_eq!(m["pickable"], false);
        assert_eq!(m["pixels"]["selected_visible"], 100, "{m}");
        let original = image::open(&png).unwrap().to_rgba8();
        let annotated = image::load_from_memory(&hpng).unwrap().to_rgba8();
        let band = m["display"]["data_rect"][1].as_u64().unwrap() as u32;
        assert_ne!(
            annotated.get_pixel(20, 20 + band),
            original.get_pixel(20, 20),
            "tower top is tinted"
        );
        assert_eq!(
            annotated.get_pixel(12, 20 + band),
            original.get_pixel(12, 20),
            "visible base is unchanged"
        );

        // Pixel-ID mode over a strip of visible base left of the tower (world x in [1,4], y in [1,19]):
        // both triangles of the base top are sampled, and nothing else.
        let strip = json!([[11.0, 11.0], [14.0, 11.0], [14.0, 29.0], [11.0, 29.0]]);
        let sel = s.write("strip.json", &json!({"schema": "3dp/model-selection-request/1", "model": r1,
            "bindings": {"poly": {"kind": "view_polygon", "request": polygon_request(&r1, &obs, &sha, &png, strip, "pixel_ids")}},
            "query": {"kind": "bound", "name": "poly"}}));
        let (code, sb, err) = run(&["model", "select", "--document", &doc, "--request", &sel]);
        assert_eq!(code, 0, "{sb} {err}");
        assert_eq!(
            sb["selection"]["membership_sha256"],
            membership_sha256(&[2, 3]),
            "{}",
            sb["report"]
        );

        // A polygon bound to a changed original image is refused and records nothing new.
        let before = snapshot(Path::new(&doc));
        let copy = s.path("copy.png");
        let mut bytes = fs::read(&png).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(&copy, bytes).unwrap();
        let tower = json!([[15.0, 15.0], [25.0, 15.0], [25.0, 25.0], [15.0, 25.0]]);
        let bad = s.write("bad.json", &json!({"schema": "3dp/model-selection-request/1", "model": r1,
            "bindings": {"poly": {"kind": "view_polygon", "request": polygon_request(&r1, &obs, &sha, &copy, tower, "centroid_visible")}},
            "query": {"kind": "bound", "name": "poly"}}));
        let (code, bb, _) = run(&["model", "select", "--document", &doc, "--request", &bad]);
        assert_ne!(code, 0, "{bb}");
        assert_eq!(snapshot(Path::new(&doc)), before);
    }
}
