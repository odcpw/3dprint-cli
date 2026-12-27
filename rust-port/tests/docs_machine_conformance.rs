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
fn machine_command_safety_and_consent_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-machine-{}", uuid::Uuid::new_v4()));
    copy_tree(&repo.join("plugin/skills/_shared/examples/docs"), &root);
    let path = root.join("machine-command.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let cases = [
        ("valid", original.clone()),
        ("no_printer", {
            let mut d = original.clone();
            d.as_object_mut().unwrap().remove("printer");
            d
        }),
        ("no_consent", {
            let mut d = original.clone();
            d["confirmation"]["response"] = json!("go ahead");
            d
        }),
        ("quoted_refusal", {
            let mut d = original.clone();
            d["confirmation"]["response"] = json!("No, do not accept --yes here.");
            d
        }),
        ("changed_command", {
            let mut d = original.clone();
            d["command"] = json!("SAVE_VARIABLE VARIABLE=value_t0 VALUE='slot2'");
            d
        }),
        ("changed_effects", {
            let mut d = original.clone();
            d["expected_duration_s"] = json!(60);
            d
        }),
        ("preemptive", {
            let mut d = original.clone();
            d["confirmation"]["utc"] = json!("2026-09-22T10:14:00Z");
            d
        }),
        ("firmware_limit", {
            let mut d = original.clone();
            d["heats"] = json!([{"component":"bed","to_c":126}]);
            d
        }),
        ("working_ceiling", {
            let mut d = original.clone();
            d["heats"] = json!([{"component":"bed","to_c":115}]);
            d
        }),
        ("print_command", {
            let mut d = original.clone();
            d["command"] = json!("SDCARD_PRINT_FILE FILENAME=test.gcode");
            d
        }),
        ("batch", {
            let mut d = original.clone();
            d["command"] = json!("G28\nM104 S200");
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
        if matches!(case, "changed_command" | "changed_effects") {
            assert_eq!(rust_output["error"]["code"], "artifact_changed");
        }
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

#[test]
fn offline_command_round_trip_binds_reviewed_effects_and_cannot_dispatch() {
    let binary = env!("CARGO_BIN_EXE_threedp-rs");
    let root = std::env::temp_dir().join(format!("3dp-command-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let request = root.join("request.json");
    let directory = root.join("review");
    let mut data = json!({
        "printer":{"id":"q2","address":"example.invalid"},
        "command":"M104 S185","heats":[],"moves":[],
        "expected_duration_s":60,"abort":"Turn off the heater. It will remain hot while cooling.",
        "leaves":"Hotend target 185 C"
    });
    let render = |d: &Value| {
        fs::write(&request, serde_json::to_vec(d).unwrap()).unwrap();
        Command::new(binary)
            .args(["gate", "machine-render"])
            .arg(&request)
            .arg("--out-dir")
            .arg(&directory)
            .arg("--json")
            .output()
            .unwrap()
    };
    let answer = |reply: &str| {
        Command::new(binary)
            .args(["gate", "machine-authorise"])
            .arg(&directory)
            .args(["--by", "test operator", "--confirmation", reply, "--json"])
            .output()
            .unwrap()
    };
    assert!(!render(&data).status.success());
    data["heats"] = json!([{"component":"hotend","to_c":185}]);
    let output = render(&data);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let gate = fs::read_to_string(directory.join("machine-gate.txt")).unwrap();
    assert!(gate.contains("M104 S185") && gate.contains("remain hot"));
    let record = directory.join("machine-command.json");
    let draft = directory.join("machine-command.draft.json");
    let original = fs::read(&draft).unwrap();
    assert!(!answer("do not use --yes").status.success());
    let mut changed: Value = serde_json::from_slice(&original).unwrap();
    changed["expected_duration_s"] = json!(180);
    fs::write(&draft, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert!(!answer("--yes").status.success());
    assert!(!record.exists());
    fs::write(&draft, &original).unwrap();
    let output = answer("--yes");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["dispatched"], false);
    assert_eq!(result["printer_contacted"], false);
    assert_eq!(run(Path::new(binary), &record).0, 0);
    assert!(!answer("--yes").status.success());
    fs::remove_dir_all(root).unwrap();
}
