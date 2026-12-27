use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, path: &Path, strict: bool) -> (i32, Value) {
    let mut command = Command::new(binary);
    command
        .args(["doc", "validate"])
        .arg(path)
        .arg("--require-artifacts");
    if strict {
        command.arg("--strict");
    }
    let output = command.output().unwrap();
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

fn assess(binary: &Path, path: &Path) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["assess", "cad"])
        .arg(path)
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

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        let dest = destination.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &dest);
        } else if item.file_type().unwrap().is_file() {
            fs::copy(item.path(), dest).unwrap();
        }
    }
}

#[test]
fn cad_document_gates_and_exact_artifacts_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-cad-{}", uuid::Uuid::new_v4()));
    copy_tree(&repo.join("plugin/skills/_shared/examples/docs"), &root);
    let document = root.join("cad-part.json");
    let original: Value = serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    for (case, changed, strict) in [
        ("valid", original.clone(), true),
        (
            "no_brief",
            {
                let mut d = original.clone();
                d.as_object_mut().unwrap().remove("brief");
                d
            },
            true,
        ),
        (
            "changed_source",
            {
                let mut d = original.clone();
                d["source"]["sha256"] = json!("0".repeat(64));
                d
            },
            true,
        ),
        (
            "unknown_field",
            {
                let mut d = original.clone();
                d["surprise"] = json!(1);
                d
            },
            true,
        ),
        (
            "threshold_exception",
            {
                let mut d = original.clone();
                d["checks"]["threshold_exceptions"] = json!([{"feature":"thin-wall","value_mm":0.5,"threshold_mm":0.8,
                "why":"Known undersized wall; redesign required."}]);
                d
            },
            true,
        ),
    ] {
        fs::write(&document, serde_json::to_vec(&changed).unwrap()).unwrap();
        let (python_code, python_output) = run(&python, &document, strict);
        let (rust_code, rust_output) = run(rust, &document, strict);
        assert_eq!(rust_code, python_code, "{case}: {rust_output}");
        if rust_code <= 1 && rust_output.get("gates").is_some() {
            assert_eq!(rust_output["gates"], python_output["gates"], "{case}");
            assert_eq!(
                rust_output["gates_unmet"], python_output["gates_unmet"],
                "{case}"
            );
            assert_eq!(
                rust_output["artifacts_unresolved"], python_output["artifacts_unresolved"],
                "{case}"
            );
        } else {
            assert_eq!(
                rust_output["error"]["code"], python_output["error"]["code"],
                "{case}"
            );
            assert_eq!(
                rust_output["error"]["field"], python_output["error"]["field"],
                "{case}"
            );
        }
    }
    fs::write(&document, serde_json::to_vec(&original).unwrap()).unwrap();
    let (python_code, python_output) = assess(&python, &document);
    let (rust_code, rust_output) = assess(rust, &document);
    assert_eq!(rust_code, python_code);
    assert_eq!(rust_output["checks"], python_output["checks"]);
    let criteria_path = root.join("assets/manufacturing-criteria.json");
    fs::write(
        &criteria_path,
        serde_json::to_vec(&json!({
            "schema":"3dp/manufacturing-criteria/1",
            "source_sha256":original["exports"][1]["file"]["sha256"],
            "minimum_wall_mm":1.2,"method":"Sectioned wall measurement"
        }))
        .unwrap(),
    )
    .unwrap();
    let mut ready = original.clone();
    ready["checks"]["manufacturing"] = json!({"path":"assets/manufacturing-criteria.json",
        "sha256":threedp_rs::evidence::digest(&criteria_path).unwrap()});
    fs::write(&document, serde_json::to_vec(&ready).unwrap()).unwrap();
    let (python_code, python_output) = assess(&python, &document);
    let (rust_code, rust_output) = assess(rust, &document);
    assert_eq!((python_code, rust_code), (0, 0));
    assert_eq!(rust_output["state"], "pass");
    assert_eq!(rust_output["checks"], python_output["checks"]);
    fs::remove_dir_all(root).unwrap();
}
