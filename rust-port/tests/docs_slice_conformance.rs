use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn copy_tree(source: &Path, dest: &Path) {
    fs::create_dir_all(dest).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        let target = dest.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &target);
        } else if item.file_type().unwrap().is_file() {
            fs::copy(item.path(), target).unwrap();
        }
    }
}
fn run(binary: &Path, document: &Path) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["doc", "validate"])
        .arg(document)
        .args(["--require-artifacts", "--strict"])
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

#[test]
fn slice_document_matches_python_gates_and_hard_refusals() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-slice-{}", uuid::Uuid::new_v4()));
    copy_tree(&repo.join("plugin/skills/_shared/examples/docs"), &root);
    let document = root.join("slice-bundle.json");
    let original: Value = serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    let cases = [
        ("valid", original.clone()),
        ("zero_filament", {
            let mut d = original.clone();
            d["grams"] = json!(0);
            d
        }),
        ("bed_overflow", {
            let mut d = original.clone();
            d["bbox_mm"][0] = json!(271.0);
            d
        }),
        ("painted_override", {
            let mut d = original.clone();
            d["gate_overridden"] = json!(["painted_input"]);
            d
        }),
        ("temperature_refused", {
            let mut d = original.clone();
            d["print_start"]["bed"] = json!(126);
            d
        }),
        ("box_material_refused", {
            let mut d = original.clone();
            d["box_mapping"] =
                json!([{"filament_index":1,"tool":0,"slot":"slot0","material":"PLA glow"}]);
            d
        }),
        ("box_mapping_inconsistent", {
            let mut d = original.clone();
            d["box_mapping"] = json!([{"filament_index":1,"tool":1,"slot":"slot0"}]);
            d
        }),
        ("not_prunable", {
            let mut d = original.clone();
            d["pruned"] = json!(["summary.json"]);
            d
        }),
        ("changed_gcode", {
            let mut d = original.clone();
            d["gcode"]["sha256"] = json!("0".repeat(64));
            d
        }),
        ("pruned_gcode", {
            let mut d = original.clone();
            d["pruned"] = json!(["plate_1.gcode"]);
            d
        }),
    ];
    for (case, data) in cases {
        fs::write(&document, serde_json::to_vec(&data).unwrap()).unwrap();
        let (python_code, python_output) = run(&python, &document);
        let (rust_code, rust_output) = run(rust, &document);
        assert_eq!(rust_code, python_code, "{case}: {rust_output}");
        if rust_output.get("gates").is_some() {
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
    fs::remove_dir_all(root).unwrap();
}
