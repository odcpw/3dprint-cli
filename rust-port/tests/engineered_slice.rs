use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use threedp_rs::engineered_slice::{EngineeredSliceOptions, normalize_prusa, normalize_qidi, run};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fixture(path: &str) -> Value {
    serde_json::from_slice(&fs::read(root().join(path)).unwrap()).unwrap()
}

fn cli(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[test]
fn captured_prusa_and_qidi_outputs_keep_distinct_time_bases() {
    let prusa = normalize_prusa(&fixture(
        "assets/slicer-tests/big-prusa/summary.json",
    ))
    .unwrap();
    assert_eq!(prusa["grams"], 60.99);
    assert_eq!(prusa["time_s"], 5258);
    assert_eq!(prusa["time_basis"], "model_only");
    assert_eq!(prusa["layer_height"], 0.16);
    assert_eq!(prusa["bbox_mm"], json!([150, 150, 4]));
    assert_eq!(prusa["filament_changes"], 0);

    let qidi = normalize_qidi(
        &fixture("assets/slicer-tests/big-qidi/result.json"),
        None,
    )
    .unwrap();
    assert_eq!(qidi["grams"], 60.961);
    assert_eq!(qidi["time_s"], 4873);
    assert_eq!(qidi["time_basis"], "total_estimated");
    assert_eq!(qidi["layer_height"], 0.16);
    assert_eq!(qidi["bbox_mm"], json!([150, 150, 4]));
    assert_eq!(qidi["filament_changes"], 0);
    assert_eq!(qidi["filaments"][0], json!({"id":1,"used_g":60.961}));
}

#[test]
fn native_self_test_and_help_expose_engineered_route() {
    let (code, self_test) = cli(&["slice", "--self-test", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(self_test["self_test"]["failed"], json!([]));
    assert!(self_test["self_test"]["checks"].as_i64().unwrap() >= 6);

    let (code, capabilities) = cli(&["capabilities", "--json"]);
    assert_eq!(code, 0);
    let names: Vec<&str> = capabilities["arguments"]["slice"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|arg| arg["name"].as_str())
        .collect();
    for name in [
        "job",
        "project",
        "model",
        "label",
        "route",
        "process",
        "filaments",
        "machine",
        "filament_ids",
        "kernel_dir",
        "self_test",
    ] {
        assert!(names.contains(&name), "missing {name}");
    }
    let (code, help) = cli(&["help", "slice"]);
    assert_eq!(code, 0);
    assert!(
        help["help"]["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|arg| arg["name"] == "route")
            .unwrap()["help"]
            .as_str()
            .unwrap()
            .contains("QIDI")
    );
}

#[test]
fn route_arguments_refuse_incompatible_or_unsafe_requests_before_slicing() {
    let directory = std::env::temp_dir().join(format!("3dp-slice-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&directory).unwrap();
    let model = root().join("assets/slicer-tests/cube20x20x10.stl");
    let options = EngineeredSliceOptions {
        project: Some(directory.clone()),
        model: Some(model.clone()),
        label: Some("first".into()),
        route: Some("prusa".into()),
        filaments: Some("filament-pla-black.json;filament-pla-white.json".into()),
        ..Default::default()
    };
    let failure = run(&options).unwrap_err();
    assert_eq!(failure.code, "multi_filament_on_prusa_route");
    assert!(!directory.join("print").exists());

    let (code, doc) = cli(&["slice", model.to_str().unwrap(), "--route", "prusa"]);
    assert_eq!(code, 2);
    assert_eq!(doc["error"]["code"], "invalid_arguments");
    let (code, doc) = cli(&[
        "slice",
        "--project",
        directory.to_str().unwrap(),
        "--model",
        model.to_str().unwrap(),
        "--label",
        "first",
        "--route",
        "qidi",
        "--process",
        "process-0.16-figurine.json",
        "--filaments",
        "filament-pla-glow.json;filament-pla-black.json",
        "--machine",
        "machine-q2-0.4-switcher.json",
    ]);
    assert_eq!(code, 2);
    assert_eq!(doc["error"]["code"], "material_refused_in_box");
    assert!(!directory.join("print").exists());
    let (code, doc) = cli(&[
        "slice",
        "--project",
        directory.to_str().unwrap(),
        "--model",
        model.to_str().unwrap(),
        "--label",
        "first",
        "--route",
        "qidi",
        "--process",
        "process-0.16-optimal.json",
        "--filaments",
        "filament-generic-pla.json",
        "--preserve-assembly",
    ]);
    assert_eq!(code, 2);
    assert_eq!(doc["error"]["code"], "invalid_arguments");
    assert!(!directory.join("print").exists());
    fs::remove_dir(directory).unwrap();
}

#[test]
#[cfg(unix)]
fn configured_prusa_path_reaches_the_kernel_and_explicit_override_wins() {
    use std::os::unix::fs::PermissionsExt;
    let directory =
        std::env::temp_dir().join(format!("3dp-configured-slicer-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(directory.join("kernels")).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_gcode-summary"), directory.join("kernels/gcode-summary")).unwrap();
    let model = directory.join("part.stl");
    fs::write(
        &model,
        include_bytes!("../src/manufacturing/example/cad/opening.stl"),
    )
    .unwrap();
    let selected = directory.join("configured-slicer");
    fs::write(&selected, b"fixture executable identity").unwrap();
    let profile = directory.join("machine.toml");
    fs::write(
        &profile,
        format!(
            "schema = \"3dp/machine/1\"\n[engines.prusa_slicer]\npaths = [{}]\n",
            json!(selected)
        ),
    )
    .unwrap();
    // Observe the real process boundary, then fail deliberately: this test does
    // not claim to slice a model or produce a valid G-code artifact.
    fs::write(
        directory.join("kernels/slice-q2-prusa.sh"),
        "#!/bin/sh\nprintf '%s' \"$PRUSA_SLICER\" > \"${2}.engine.txt\"\nexit 4\n",
    )
    .unwrap();
    fs::set_permissions(directory.join("kernels/slice-q2-prusa.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    for (label, override_path) in [
        ("profile", None),
        ("override", Some("/explicit/prusa-slicer")),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_threedp-rs"));
        command
            .args(["slice", "--project"])
            .arg(&directory)
            .arg("--model")
            .arg(&model)
            .args(["--label", label, "--route", "prusa", "--kernel-dir"])
            .arg(directory.join("kernels"))
            .env("THREEDP_ROOT", root())
            .env("THREEDP_MACHINE_PROFILE", &profile)
            .env_remove("PRUSA_SLICER");
        if let Some(value) = override_path {
            command.env("PRUSA_SLICER", value);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        let response: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(response["ok"], false);
        let receipt = fs::read_dir(directory.join("print"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .ends_with(&format!("{label}.engine.txt"))
            })
            .unwrap_or_else(|| {
                panic!(
                    "kernel did not run: {response}; stderr={}",
                    String::from_utf8_lossy(&output.stderr)
                )
            });
        assert_eq!(
            fs::read_to_string(receipt).unwrap(),
            override_path
                .map(str::to_owned)
                .unwrap_or_else(|| selected.display().to_string())
        );
    }
    fs::remove_dir_all(directory).unwrap();
}
