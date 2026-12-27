use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, path: &Path, route: Option<&str>, physical: bool) -> (i32, Value) {
    let mut cmd = Command::new(binary);
    cmd.args(["qa", "fit"]).arg(path).arg("--json");
    if let Some(route) = route {
        cmd.arg("--route").arg(route);
    }
    if physical {
        cmd.arg("--physical-evidence");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut value: Value = serde_json::from_slice(&out.stdout).unwrap();
    value.as_object_mut().unwrap().remove("meta");
    value.as_object_mut().unwrap().remove("error");
    value.as_object_mut().unwrap().remove("recovery");
    (out.status.code().unwrap(), value)
}

#[test]
fn fit_matches_python_for_routes_noise_and_physical_citation() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let example = repo.join("plugin/skills/_shared/examples/docs/measurement.json");
    let original: Value = serde_json::from_slice(&fs::read(example).unwrap()).unwrap();
    let temp = std::env::temp_dir().join(format!("3dp-rs-qa-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let mut cases = vec![("ordinary", original.clone())];
    let mut noisy = original.clone();
    noisy["features"][0]["measured_mm"] = json!([20.05, 20.30, 20.11]);
    cases.push(("noisy", noisy));
    let mut single = original.clone();
    single["features"]
        .as_array_mut()
        .unwrap()
        .retain(|f| f["id"] != "outer_x_100");
    cases.push(("single", single));
    let mut growing = original.clone();
    growing["features"][2]["measured_mm"] = json!([7.90, 7.91]);
    growing["features"][3]["measured_mm"] = json!([15.60, 15.61]);
    cases.push(("growing", growing));
    for (name, document) in cases {
        let path = temp.join(format!("{name}.json"));
        fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();
        for route in [None, Some("qidi_studio"), Some("prusaslicer")] {
            for physical in [false, true] {
                let (pc, p) = run(&python, &path, route, physical);
                let (rc, r) = run(rust, &path, route, physical);
                assert_eq!(pc, rc, "{name} {route:?} {physical}");
                assert_eq!(p, r, "{name} {route:?} {physical}");
            }
        }
    }
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn history_counts_a_print_once_and_rejects_unconfirmed_changes() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let examples = root.join("plugin/skills/_shared/examples/docs");
    let mut record: Value =
        serde_json::from_slice(&fs::read(examples.join("measurement.json")).unwrap()).unwrap();
    for pointer in [
        "/readback/path",
        "/print/authorisation/path",
        "/part/cad_part/path",
    ] {
        let path = record.pointer_mut(pointer).unwrap();
        *path = json!(examples.join(path.as_str().unwrap()));
    }
    let project = std::env::temp_dir().join(format!("3dp-history-{}", uuid::Uuid::new_v4()));
    let dir = project.join("qa/measurement");
    fs::create_dir_all(&dir).unwrap();
    let bytes = serde_json::to_vec(&record).unwrap();
    fs::write(dir.join("a.json"), &bytes).unwrap();
    fs::write(dir.join("copy.json"), &bytes).unwrap();
    record["features"][0]["measured_mm"][0] = json!(20.12);
    fs::write(
        dir.join("edited.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["qa", "history", "--project"])
        .arg(&project)
        .env("THREEDP_ROOT", root)
        .output()
        .unwrap();
    fs::remove_dir_all(project).unwrap();
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(result.status.code(), Some(1), "{report}");
    assert_eq!(report["error"]["code"], "incomplete_history");
    assert_eq!(report["excluded"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(
        report["excluded"][0]["path"],
        json!(dir.join("edited.json"))
    );
    let group = &report["groups"][0];
    assert_eq!(group["sources"].as_array().unwrap().len(), 1);
    assert_eq!(group["defects"][0]["recurring"], false);
    let feature = group["features"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["feature"]["id"] == "outer_x_20")
        .unwrap();
    assert_eq!(feature["median_error_mm"], 0.14);
    assert_eq!(feature["observations"], 1);
}

#[test]
fn coupon_without_a_configured_cad_interpreter_refuses_before_writing() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let output_dir = std::env::temp_dir().join(format!("3dp-missing-cad-{}", uuid::Uuid::new_v4()));
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["qa", "coupon", "--out-dir"])
        .arg(&output_dir)
        .env("THREEDP_ROOT", root)
        .env("THREEDP_MACHINE_PROFILE", root.join("missing-machine-profile.toml"))
        .env_remove("THREEDP_BUILD123D_PYTHON")
        .env_remove("THREEDP_INTERPRETER_CAD")
        .output().unwrap();
    assert_eq!(result.status.code(), Some(3), "{}", String::from_utf8_lossy(&result.stderr));
    let envelope: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "environment_unavailable");
    assert!(envelope["error"]["message"].as_str().unwrap().contains("CAD Python interpreter"));
    assert!(!envelope["recovery"].as_array().unwrap().is_empty());
    assert!(!output_dir.exists());
}
