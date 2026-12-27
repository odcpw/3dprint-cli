use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, path: &Path) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["doc", "validate"])
        .arg(path)
        .arg("--require-artifacts")
        .arg("--strict")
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
fn print_authorisation_safety_matches_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-auth-{}", uuid::Uuid::new_v4()));
    copy_tree(&repo.join("plugin/skills/_shared/examples/docs"), &root);
    let path = root.join("print-authorisation.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let cases = [
        ("valid", original.clone()),
        ("no_consent", {
            let mut d = original.clone();
            d["confirmation"]["response"] = json!("go ahead");
            d
        }),
        ("quoted_refusal", {
            let mut d = original.clone();
            d["confirmation"]["response"] = json!("No, I did not say --yes.");
            d
        }),
        ("edited_schedule", {
            let mut d = original.clone();
            d["temperature_schedule"][0]["target_c"] = json!(55);
            d
        }),
        ("preemptive", {
            let mut d = original.clone();
            d["confirmation"]["utc"] = json!("2026-09-21T09:29:00Z");
            d
        }),
        ("not_ready", {
            let mut d = original.clone();
            d["preconditions"]["klippy_ready"] = json!(false);
            d
        }),
        ("bed_firmware", {
            let mut d = original.clone();
            d["print_start"]["bed_c"] = json!(126);
            d
        }),
        ("hotend_firmware", {
            let mut d = original.clone();
            d["print_start"]["hotend_c"] = json!(376);
            d
        }),
        ("chamber_clamp", {
            let mut d = original.clone();
            d["print_start"]["chamber_c"] = json!(66);
            d
        }),
        ("bed_working_ceiling", {
            let mut d = original.clone();
            d["print_start"]["bed_c"] = json!(115);
            d
        }),
        ("outside_bed", {
            let mut d = original.clone();
            d["footprint"]["max_mm"][0] = json!(271);
            d
        }),
        ("excluded_corner", {
            let mut d = original.clone();
            d["footprint"]["min_mm"] = json!([0, 0]);
            d["footprint"]["max_mm"] = json!([20, 20]);
            d
        }),
        ("bare_mcodes", {
            let mut d = original.clone();
            d["print_start"]["source"] = json!("mcodes");
            d
        }),
        ("macro_default", {
            let mut d = original.clone();
            d["print_start"]["chamber_source"] = json!("macro_default");
            d
        }),
        ("warning", {
            let mut d = original.clone();
            d["warnings"] = json!(["thin wall"]);
            d
        }),
        ("remote_name", {
            let mut d = original.clone();
            d["remote"]["filename"] = json!("gcodes/other.gcode");
            d
        }),
        ("multi_material", {
            let mut d = original.clone();
            d["material"]
                .as_array_mut()
                .unwrap()
                .push(json!({"tool":1,"name":"White PLA","type":"PLA"}));
            d
        }),
        ("ambiguous_name", {
            let mut d = original.clone();
            d["printer_filename"] = json!("plate_1.gcode");
            d
        }),
        ("changed_gate", {
            let mut d = original.clone();
            d["gate"]["sha256"] = json!("0".repeat(64));
            d
        }),
    ];
    for (case, data) in cases {
        fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
        let (python_code, python_output) = run(&python, &path);
        let (rust_code, rust_output) = run(rust, &path);
        assert_eq!(rust_code == 0, case == "valid", "{case}: {rust_output}");
        assert_eq!(rust_code, python_code, "{case}: {rust_output}");
        if python_output.get("gates").is_some() {
            assert_eq!(rust_output["gates"], python_output["gates"], "{case}");
            assert_eq!(
                rust_output["gates_unmet"], python_output["gates_unmet"],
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
