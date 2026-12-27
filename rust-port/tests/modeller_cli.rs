//! The real executable must expose native model work through the existing 3dp envelope.
use serde_json::{Value, json};
use std::{fs, path::PathBuf, process::Command};

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("modeller-cli-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn source(&self) -> PathBuf {
        let path = self.0.join("surface.stl");
        fs::write(&path, b"solid surface\nfacet normal 0 1 0\nouter loop\nvertex 0 0 0\nvertex 2 0 0\nvertex 0 0 4\nendloop\nendfacet\nendsolid surface\n").unwrap();
        path
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn run(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    assert_eq!(body["schema"], "3dp/1");
    assert!(body["ok"].is_boolean());
    assert!(body.get("errors").is_none());
    let code = output.status.code().unwrap();
    if code != 0 {
        assert!(body["error"].is_object(), "{body}");
        assert!(
            body["recovery"].as_array().is_some_and(|x| !x.is_empty()),
            "{body}"
        );
    }
    (code, body)
}

#[test]
fn workspace_import_reopens_exact_revision_and_refuses_overwrite() {
    for artwork in [false, true] {
        let scratch = Scratch::new();
        if artwork {
            fs::write(scratch.0.join("job.json"), b"{}").unwrap();
        }
        let source = scratch.source();
        let source_before = fs::read(&source).unwrap();
        let args = [
            "model",
            "import",
            "--source",
            source.to_str().unwrap(),
            "--workspace",
            scratch.0.to_str().unwrap(),
            "--name",
            "surface",
            "--stl-unit-mm",
            "1",
            "--height-mm",
            "12",
        ];
        let (code, imported) = run(&args);
        assert_eq!(code, 0, "{imported}");
        assert_eq!(imported["qualification"]["geometry"], "unchecked");
        let document = scratch
            .0
            .join(if artwork { "derived" } else { "cad" })
            .join("model-surface");
        assert!(document.join("model.json").is_file());
        let head_before = fs::read(document.join("model.json")).unwrap();
        let (code, observed) = run(&["model", "observe", "--document", document.to_str().unwrap()]);
        assert_eq!(code, 0, "{observed}");
        assert_eq!(observed["revision"], imported["document"]["revision"]);
        assert_eq!(
            observed["revision_sha256"],
            imported["document"]["revision_sha256"]
        );
        assert_eq!(observed["document_id"], imported["document"]["document_id"]);
        assert_eq!(observed["summary"]["counts"]["stored_triangles"], 1);
        assert_eq!(
            observed["summary"]["normalization"]["reapplied_by_observe"],
            false
        );
        let (code, refused) = run(&args);
        assert_eq!(code, 5, "{refused}");
        assert_eq!(fs::read(document.join("model.json")).unwrap(), head_before);
        assert_eq!(fs::read(source).unwrap(), source_before);
    }
}

#[test]
fn bad_units_and_budget_leave_source_and_destination_untouched() {
    let scratch = Scratch::new();
    let source = scratch.source();
    let before = fs::read(&source).unwrap();
    for flags in [
        vec![],
        vec!["--stl-unit-mm", "NaN"],
        vec!["--stl-unit-mm", "1", "--max-source-bytes", "16"],
        vec!["--stl-unit-mm", "1", "--max-triangles", "0"],
    ] {
        let document = scratch.0.join("rejected");
        let mut args = vec![
            "model",
            "import",
            "--source",
            source.to_str().unwrap(),
            "--document",
            document.to_str().unwrap(),
        ];
        args.extend(flags);
        let (code, rejected) = run(&args);
        assert_ne!(code, 0, "{rejected}");
        assert!(rejected["error"]["field"].is_string(), "{rejected}");
        assert!(!document.exists());
        assert_eq!(fs::read(&source).unwrap(), before);
    }
}

#[test]
fn observation_pages_reach_objects_after_the_first_page() {
    let scratch = Scratch::new();
    let source = scratch.source();
    let one = fs::read_to_string(&source).unwrap();
    let many = (0..40)
        .map(|i| one.replace("surface", &format!("surface-{i}")))
        .collect::<String>();
    fs::write(&source, many).unwrap();
    let document = scratch.0.join("many");
    let (code, body) = run(&[
        "model",
        "import",
        "--source",
        source.to_str().unwrap(),
        "--document",
        document.to_str().unwrap(),
        "--stl-unit-mm",
        "1",
    ]);
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["summary"]["objects"]["next_offset"], 32);
    let (code, page) = run(&[
        "model",
        "observe",
        "--document",
        document.to_str().unwrap(),
        "--object-offset",
        "32",
        "--object-limit",
        "8",
        "--mesh-offset",
        "32",
        "--mesh-limit",
        "8",
        "--max-topology-triangles",
        "0",
    ]);
    assert_eq!(code, 0, "{page}");
    let objects = page["summary"]["objects"]["items"].as_array().unwrap();
    assert_eq!(objects.len(), 8);
    assert_eq!(objects[0]["name"], "surface-32");
    assert_eq!(objects[7]["name"], "surface-39");
    // This page is still a subset of all objects, but there is no later page.
    assert_eq!(page["summary"]["objects"]["truncated"], true);
    assert!(page["summary"]["objects"]["next_offset"].is_null());
}

#[test]
fn optional_derived_metric_failure_does_not_discard_a_valid_import() {
    let scratch = Scratch::new();
    let source = scratch.source();
    fs::write(&source, b"solid extreme\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1e200 0 0\nvertex 0 1e200 0\nendloop\nendfacet\nendsolid extreme\n").unwrap();
    let document = scratch.0.join("extreme");
    let (code, body) = run(&[
        "model",
        "import",
        "--source",
        source.to_str().unwrap(),
        "--document",
        document.to_str().unwrap(),
        "--stl-unit-mm",
        "1",
    ]);
    assert_eq!(code, 0, "{body}");
    assert!(document.join("model.json").is_file());
    assert!(body["summary"].is_null(), "{body}");
    assert_eq!(
        body["observation_error"]["code"],
        "nonfinite_derived_metric"
    );
    let (code, status) = run(&["model", "status", "--document", document.to_str().unwrap()]);
    assert_eq!(code, 0, "{status}");
    assert_eq!(status["document"]["source"], body["document"]["source"]);
}

#[test]
fn invalid_workspace_failure_names_the_argument() {
    let scratch = Scratch::new();
    let source = scratch.source();
    let workspace = scratch.0.join("absent");
    let (code, body) = run(&[
        "model",
        "import",
        "--source",
        source.to_str().unwrap(),
        "--workspace",
        workspace.to_str().unwrap(),
        "--name",
        "part",
        "--stl-unit-mm",
        "1",
    ]);
    assert_eq!(code, 2, "{body}");
    assert_eq!(body["error"]["field"], "workspace");
    assert!(!workspace.exists());
}

#[test]
fn discovery_names_the_actual_native_model_commands() {
    let (code, body) = run(&["capabilities"]);
    assert_eq!(code, 0, "{body}");
    assert_eq!(
        body["native_model"]["commands"],
        serde_json::json!([
            "model import",
            "model status",
            "model observe",
            "model check",
            "model measure",
            "model fragile",
            "model export",
            "model pick",
            "model select",
            "model feature",
            "model edit",
            "model repair",
            "model accept",
            "model undo",
            "model feedback",
            "model prepare",
            "model view-export"
        ])
    );
    assert_eq!(body["native_model"]["feedback"]["command"], "model feedback");
    // The step vocabulary in order; `text` runs only when a request asks for text.
    assert_eq!(
        body["native_model"]["prepare"]["steps"],
        json!(["scale_place", "check", "repair", "thicken", "base", "text", "export", "slice", "feedback"])
    );
    assert_eq!(body["native_model"]["prepare"]["optional_steps"], json!(["text"]));
    assert_eq!(body["native_model"]["prepare"]["printing"], false);
    assert_eq!(body["native_model"]["printing"], false);
    assert_eq!(body["native_model"]["view_export"]["manufacturing_artifact"], false);
}
