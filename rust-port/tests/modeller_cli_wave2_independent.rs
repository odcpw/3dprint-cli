//! Compiled-binary regressions for the wave-2 model CLI (STATE/cli-wave2.rs proposal):
//! a non-clear check keeps its located report under exit 1, and a sections-only observation
//! publishes without the renderer. Few, decisive cases; the unit/request tests cover the rest.
//! Scratch; root integrates after the CLI is applied.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("fm-cli-wave2-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&p).unwrap();
        Self(fs::canonicalize(&p).unwrap())
    }
    fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Run the real binary; every exit must carry the 3dp/1 envelope, and non-zero exits an
/// error object and recovery. Stderr is returned for failure messages.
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

/// Outward tetra (0,0,0),(10,0,0),(0,10,0),(0,0,10) as ASCII STL facets, in this order.
const TETRA: [[[f64; 3]; 3]; 4] = [
    [[0.0, 0.0, 0.0], [0.0, 10.0, 0.0], [10.0, 0.0, 0.0]],
    [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]],
    [[0.0, 0.0, 0.0], [0.0, 0.0, 10.0], [0.0, 10.0, 0.0]],
    [[10.0, 0.0, 0.0], [0.0, 10.0, 0.0], [0.0, 0.0, 10.0]],
];

fn stl(facets: &[[[f64; 3]; 3]]) -> String {
    let mut s = String::from("solid part\n");
    for f in facets {
        s += "facet normal 0 0 0\nouter loop\n";
        for v in f {
            s += &format!("vertex {} {} {}\n", v[0], v[1], v[2]);
        }
        s += "endloop\nendfacet\n";
    }
    s + "endsolid part\n"
}

fn import(s: &Scratch, name: &str, facets: &[[[f64; 3]; 3]]) -> (String, Value) {
    let source = s.0.join(format!("{name}.stl"));
    fs::write(&source, stl(facets)).unwrap();
    let doc = s.path(name);
    let (code, body, err) = run(&[
        "model",
        "import",
        "--source",
        source.to_str().unwrap(),
        "--stl-unit-mm",
        "1",
        "--document",
        &doc,
    ]);
    assert_eq!(code, 0, "{body} {err}");
    (doc, body["document"].clone())
}

#[test]
fn a_non_clear_check_exits_1_and_keeps_its_located_report() {
    let s = Scratch::new();
    // Positive control: the closed tetra is clear and exits 0.
    let (closed, _) = import(&s, "closed", &TETRA);
    let (code, body, err) = run(&["model", "check", "--document", &closed]);
    assert_eq!(code, 0, "{body} {err}");
    assert_eq!(body["checks"]["all_clear"], true, "{body}");

    // Facet 3 removed: boundary edges 1-2, 2-3, 3-1 lie on facets 0, 1 and 2.
    let (open, record) = import(&s, "open", &TETRA[..3]);
    let (code, body, err) = run(&["model", "check", "--document", &open]);
    assert_eq!(code, 1, "{body} {err}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"]["code"], "model_checks_not_clear", "{body}");
    assert_eq!(body["error"]["field"], "checks");
    // The report is retained, bound to the exact revision, and located.
    let checks = &body["checks"];
    assert_eq!(checks["all_clear"], false, "{body}");
    assert_eq!(body["model"]["document_id"], record["document_id"]);
    assert_eq!(body["model"]["revision"], record["revision"]);
    assert_eq!(body["model"]["revision_sha256"], record["revision_sha256"]);
    let boundary = checks["checks"]
        .as_array()
        .expect("check sections retained")
        .iter()
        .find(|c| c["check"] == "boundary_edges")
        .expect("boundary_edges section");
    assert_eq!(
        boundary["status"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("failed")
    );
    let mut faces: Vec<u64> = boundary["examples"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| {
            e["faces"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| f["face"].as_u64().unwrap())
        })
        .collect();
    faces.sort_unstable();
    faces.dedup();
    assert_eq!(faces, vec![0, 1, 2], "{boundary}");

    // A misspelled check request is refused, not run with defaults.
    let typo = s.0.join("typo.json");
    fs::write(
        &typo,
        br#"{"schema":"3dp/model-check-request/1","options":{"scop":"world"}}"#,
    )
    .unwrap();
    let (code, body, _) = run(&[
        "model",
        "check",
        "--document",
        &open,
        "--request",
        typo.to_str().unwrap(),
    ]);
    assert_eq!(
        (code, body["error"]["code"].as_str()),
        (2, Some("invalid_model_request")),
        "{body}"
    );
    assert!(
        body.get("checks").is_none_or(Value::is_null),
        "a refused request produced a report: {body}"
    );
}

#[test]
fn a_sections_only_observation_publishes_without_the_renderer() {
    let s = Scratch::new();
    let (doc, record) = import(&s, "part", &TETRA);
    let request = s.0.join("sections.json");
    fs::write(
        &request,
        br#"{"schema":"3dp/model-observe-request/1","sections":[{"id":"z2","plane":[0,0,1,-2],
            "camera":{"type":"fit","direction":[0,0,-1],"up":[0,1,0],"width":64,"height":64}}]}"#,
    )
    .unwrap();
    let out = s.path("obs");
    let (code, body, err) = run(&[
        "model",
        "observe",
        "--document",
        &doc,
        "--request",
        request.to_str().unwrap(),
        "--output",
        &out,
    ]);
    assert_eq!(code, 0, "{body} {err}");
    assert_eq!(
        body["renderer"]["used"], false,
        "sections must not need the GPU renderer: {body}"
    );
    let bytes = fs::read(Path::new(&out).join("observation.json")).unwrap();
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(body["manifest_sha256"].as_str(), Some(digest.as_str()));
    let m: Value = serde_json::from_slice(&bytes).unwrap();
    for key in ["document_id", "revision", "revision_sha256"] {
        assert_eq!(m["model"][key], record[key], "{key}");
    }
    assert_eq!(m["views"].as_array().map(Vec::len), Some(0));
    assert_eq!(m["sections"].as_array().map(Vec::len), Some(1));
    let image = Path::new(&out).join(m["sections"][0]["image"]["path"].as_str().unwrap());
    assert_eq!(&fs::read(image).unwrap()[..8], b"\x89PNG\r\n\x1a\n");

    // Adverse: --request needs --output; an existing output is untouched; a typo publishes nothing.
    let (code, _, _) = run(&[
        "model",
        "observe",
        "--document",
        &doc,
        "--request",
        request.to_str().unwrap(),
    ]);
    assert_eq!(code, 2);
    let before = fs::read(Path::new(&out).join("observation.json")).unwrap();
    let (code, body, _) = run(&[
        "model",
        "observe",
        "--document",
        &doc,
        "--request",
        request.to_str().unwrap(),
        "--output",
        &out,
    ]);
    assert_eq!(code, 5, "{body}");
    assert_eq!(
        fs::read(Path::new(&out).join("observation.json")).unwrap(),
        before
    );
    let typo = s.0.join("typo.json");
    fs::write(
        &typo,
        br#"{"schema":"3dp/model-observe-request/1","section":[]}"#,
    )
    .unwrap();
    let never = s.path("never");
    let (code, body, _) = run(&[
        "model",
        "observe",
        "--document",
        &doc,
        "--request",
        typo.to_str().unwrap(),
        "--output",
        &never,
    ]);
    assert_eq!(
        (code, body["error"]["code"].as_str()),
        (2, Some("invalid_model_request")),
        "{body}"
    );
    assert!(!Path::new(&never).exists());
}
