use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture(root: &Path, lane: &str, stale: bool) -> (PathBuf, PathBuf) {
    let project = root.join(format!("{lane}-project"));
    let source = root.join(format!("{lane}-source"));
    fs::create_dir_all(project.join("brief")).unwrap();
    fs::create_dir_all(&source).unwrap();
    fs::write(project.join("brief/brief.md"), b"brief\n").unwrap();
    fs::write(source.join("widget.step"), b"step\n").unwrap();
    fs::write(source.join("widget.step.stl"), b"mesh\n").unwrap();
    fs::write(source.join("widget.py"), b"build123d script\n").unwrap();
    fs::write(source.join("printability.json"), b"{}\n").unwrap();
    let source_sha = if stale {
        "0".repeat(64)
    } else {
        threedp_rs::evidence::digest(&source.join("widget.step.stl")).unwrap()
    };
    let report = json!({"ok":true,"source_sha256":source_sha,"intersections":{"status":"clear","complete":true},"gates":{"watertight":true,"outward_winding":true,"finite":true,"nondegenerate":true,"duplicate_faces":true,"self_intersections":true}});
    fs::write(
        source.join("check.json"),
        serde_json::to_vec(&report).unwrap(),
    )
    .unwrap();
    (project, source)
}

fn run(binary: &Path, project: &Path, source: &Path, extra: &[&str]) -> (i32, Value) {
    record(
        binary,
        project,
        source,
        r#"{"build123d_mcp":"1.0","build123d":"2.0"}"#,
        extra,
    )
}

fn record(
    binary: &Path,
    project: &Path,
    source: &Path,
    toolchain: &str,
    extra: &[&str],
) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["cad", "record", "--project"])
        .arg(project)
        .args(["--part", "widget", "--from"])
        .arg(source)
        .args([
            "--brief",
            "brief/brief.md",
            "--toolchain-json",
            toolchain,
            "--export-check",
        ])
        .arg(source.join("check.json"))
        .arg("--printability")
        .arg(source.join("printability.json"))
        .arg("--validate-passed")
        .args(extra)
        .arg("--json")
        .env("SOURCE_DATE_EPOCH", "1780000000")
        .output()
        .unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

fn normalized(value: &Value, root: &Path) -> Value {
    let mut value = value.clone();
    value.as_object_mut().unwrap().remove("meta");
    let text = serde_json::to_string(&value)
        .unwrap()
        .replace(&root.display().to_string(), "<ROOT>");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn cad_record_moves_exact_mesh_and_rejects_stale_report_before_move() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-cad-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let (py_project, py_source) = fixture(&root, "py", false);
    let (rs_project, rs_source) = fixture(&root, "rs", false);
    let (py_code, py_value) = run(&python, &py_project, &py_source, &[]);
    let (rs_code, rs_value) = run(rust, &rs_project, &rs_source, &[]);
    assert_eq!((py_code, rs_code), (0, 0));
    let p = normalized(&py_value, &root)
        .to_string()
        .replace("py-project", "PROJECT")
        .replace("py-source", "SOURCE");
    let r = normalized(&rs_value, &root)
        .to_string()
        .replace("rs-project", "PROJECT")
        .replace("rs-source", "SOURCE");
    assert_eq!(p, r);
    let mut py_doc: Value =
        serde_json::from_slice(&fs::read(py_project.join("cad/widget.cad-part.json")).unwrap())
            .unwrap();
    let mut rs_doc: Value =
        serde_json::from_slice(&fs::read(rs_project.join("cad/widget.cad-part.json")).unwrap())
            .unwrap();
    py_doc["created_utc"] = json!("TIMESTAMP");
    rs_doc["created_utc"] = json!("TIMESTAMP");
    assert_eq!(py_doc, rs_doc);
    assert!(rs_project.join("cad/widget.stl").is_file());
    assert!(!rs_source.join("widget.step.stl").exists());
    for (lane, version, extension, expected) in [
        (
            "solidcraft",
            "solidcraft-cli 0.62.0\n",
            "sc",
            json!({"source":"solidcraft_cli","solidcraft":"0.62.0"}),
        ),
        (
            "standalone",
            r#"{"build123d":"0.11.1"}"#,
            "py",
            json!({"source":"importlib","build123d":"0.11.1"}),
        ),
    ] {
        let (project, source) = fixture(&root, lane, false);
        let name = format!("widget.{extension}");
        if extension == "sc" {
            fs::write(source.join(&name), b"editable solidcraft fixture\n").unwrap();
            let (code, failure) = record(
                rust,
                &project,
                &source,
                version,
                &["--toolchain-source", "importlib"],
            );
            assert_eq!(code, 2);
            assert_eq!(failure["error"]["code"], "toolchain");
            assert!(!project.join("cad").exists());
        }
        let sha = threedp_rs::evidence::digest(&source.join(&name)).unwrap();
        let (code, value) = record(rust, &project, &source, version, &[]);
        assert_eq!(code, 0, "{value}");
        let doc = threedp_rs::docs_cad::validate(&project.join("cad/widget.cad-part.json"), true)
            .unwrap();
        assert_eq!(doc.data["source"], json!({"path":name,"sha256":sha}));
        assert_eq!(doc.data["toolchain"], expected);
        if extension == "sc" {
            assert!(source.join("widget.py").is_file());
        }
    }
    for lane in ["bad-py", "bad-rs"] {
        let (_, source) = fixture(&root, lane, true);
        let project = root.join(format!("{lane}-project"));
        let binary = if lane == "bad-py" { &python } else { rust };
        let (code, value) = run(binary, &project, &source, &[]);
        assert_eq!(code, 2);
        assert_eq!(value["error"]["code"], "export_unclean");
        assert!(source.join("widget.step.stl").is_file());
        assert!(!project.join("cad").exists());
    }
    let validator = root.join("validator.py");
    fs::write(
        &validator,
        b"import json\nprint(json.dumps({'ok': True, 'gates': []}))\n",
    )
    .unwrap();
    let validator_flag = validator.to_str().unwrap();
    for (lane, binary) in [("alternate-py", python.as_path()), ("alternate-rs", rust)] {
        let (project, source) = fixture(&root, lane, false);
        let (code, value) = run(
            binary,
            &project,
            &source,
            &["--validate-doc", validator_flag],
        );
        assert_eq!(code, 0, "{value}");
        assert_eq!(value["validate_doc"], json!({"ok":true,"gates":[]}));
    }
    fs::remove_dir_all(root).unwrap();
}
