#[path = "fixtures/gate_profiles.rs"]
mod gate_profiles;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

use threedp_rs::evidence::digest;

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

fn save(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn prepare(binary: &Path, root: &Path) {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/gate_authorise.json")).unwrap();
    fs::create_dir_all(root).unwrap();
    let gcode = root.join("plate_1.gcode");
    fs::write(&gcode, fixture["gcode"].as_str().unwrap()).unwrap();
    let mut bundle = fixture["bundle"].clone();
    bundle["gcode"] = json!({"path":"plate_1.gcode","sha256":digest(&gcode).unwrap()});
    gate_profiles::attach(root, &mut bundle, false);
    save(&root.join("summary.json"), &bundle);
    fs::write(
        root.join("slicer.log"),
        "Controlled offline fixture; no warnings.\n",
    )
    .unwrap();
    save(
        &root.join("printer-state.json"),
        &json!({
            "id":"q2","address":"100.0.0.1:7125","klippy_state":"ready",
            "print_stats_state":"standby","virtual_sdcard_is_active":false,
            "software_version":"v0.12.0","temps_now":"nozzle 24/0 C  bed 23/0 C  chamber 24/0 C"
        }),
    );
    save(
        &root.join("remote-metadata.json"),
        &json!({
            "filename":"q2-test-0001-cube.gcode","root":"gcodes",
            "size":fs::metadata(&gcode).unwrap().len(),"modified_utc":"2026-09-15T00:00:00Z"
        }),
    );
    let output = Command::new(binary)
        .args(["gate", "render"])
        .arg(&gcode)
        .args(["--printer-filename", "q2-test-0001-cube.gcode"])
        .arg("--printer-state")
        .arg(root.join("printer-state.json"))
        .arg("--remote-metadata")
        .arg(root.join("remote-metadata.json"))
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run(binary: &Path, root: &Path, confirmation: &str) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["gate", "authorise"])
        .arg(root.join("plate_1.gcode"))
        .arg("--gate")
        .arg(root.join("gate.txt"))
        .arg("--confirmation")
        .arg(confirmation)
        .args(["--by", "the operator"])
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
fn answered_gate_and_refusals_never_contact_printer() {
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-gate-auth-{}", uuid::Uuid::new_v4()));
    prepare(rust, &root.join("prepared"));
    for (case, expected_code, expected_error) in [
        ("unconfirmed", 2, Some("unconfirmed")),
        ("denial", 2, Some("unconfirmed")),
        ("prefix", 2, Some("unconfirmed")),
        ("changed_profile", 5, Some("artifact_changed")),
        ("changed_material", 5, Some("artifact_changed")),
        ("changed_gate", 5, Some("artifact_changed")),
        ("missing_draft", 2, Some("invalid_arguments")),
        ("support_warning", 1, Some("slicer_support_warnings")),
        ("success", 0, None),
    ] {
        let target = root.join(case);
        copy_tree(&root.join("prepared"), &target);
        match case {
            "changed_profile" => fs::write(target.join("filament-2.json"), "{}").unwrap(),
            "changed_material" => {
                let path = target.join("authorisation.draft.json");
                let mut draft: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                draft["material"][0]["name"] = json!("something else");
                save(&path, &draft);
            }
            "changed_gate" => {
                let gate = target.join("gate.txt");
                fs::write(
                    &gate,
                    format!(
                        "{}\nedited after draft\n",
                        fs::read_to_string(&gate).unwrap()
                    ),
                )
                .unwrap();
            }
            "missing_draft" => fs::remove_file(target.join("authorisation.draft.json")).unwrap(),
            "support_warning" => fs::write(
                target.join("slicer.log"),
                "[warning] floating regions need supports\n",
            )
            .unwrap(),
            _ => (),
        }
        let confirmation = match case {
            "unconfirmed" => "go ahead",
            "denial" => "No, I did not say --yes.",
            "prefix" => "--yesterday",
            _ => "--yes",
        };
        let (code, output) = run(rust, &target, confirmation);
        assert_eq!(code, expected_code, "{case}: {output}");
        assert_eq!(output["ok"], json!(code == 0));
        if let Some(error) = expected_error {
            assert_eq!(output["error"]["code"], error, "{case}");
            assert!(!target.join("authorisation.json").exists(), "{case}");
        } else {
            assert_eq!(output["printer_contacted"], false);
            assert_eq!(
                output["validation"]["document"],
                "3dp/print-authorisation/1"
            );
            let document: Value =
                serde_json::from_slice(&fs::read(target.join("authorisation.json")).unwrap())
                    .unwrap();
            assert_eq!(document["schema"], "3dp/print-authorisation/1");
            assert_eq!(
                document["gcode"]["sha256"],
                digest(&target.join("plate_1.gcode")).unwrap()
            );
            assert_eq!(document["printer_filename"], "q2-test-0001-cube.gcode");
            let (second_code, second) = run(rust, &target, confirmation);
            assert_eq!(second_code, 5);
            assert_eq!(second["error"]["code"], "already_exists");
        }
    }
    fs::remove_dir_all(root).unwrap();
}
