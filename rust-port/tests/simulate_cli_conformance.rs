use std::fs;
use std::process::Command;

use serde_json::{Value, json};

fn call(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["schema"], "3dp/1");
    assert!(body.get("errors").is_none());
    (output.status.code().unwrap(), body)
}

#[test]
fn simulated_print_writes_report_mesh_scope_and_refuses_overwrite() {
    let root = std::env::temp_dir().join(format!("3dp-sim-cli-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("part.gcode");
    fs::write(&source, "G90\nM83\nT0\nG92 E0\n; support_top_z_distance = 0.2\n; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.2 F600\nG1 X10 Y0 E0.4 F600\nG1 X10 Y10 E0.4\nG1 X0 Y10 E0.4\nG1 X0 Y0 E0.4\n").unwrap();
    let directory = root.join("simulation");
    let args = [
        "simulate",
        "run",
        source.to_str().unwrap(),
        "--output",
        directory.to_str().unwrap(),
        "--json",
    ];
    let (code, body) = call(&args);
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["command"], "simulate run");
    assert!(body["summary"]["elements"].as_u64().unwrap_or(0) > 0);
    assert!(directory.join("simulation.json").is_file());
    assert!(directory.join("physics-scope.json").is_file());
    assert!(directory.join("print.mesh").is_file());
    let report: Value =
        serde_json::from_slice(&fs::read(directory.join("simulation.json")).unwrap()).unwrap();
    assert_eq!(report["prediction_kind"], "prospective_model");
    let (code, again) = call(&args);
    assert_eq!(code, 5);
    assert_eq!(again["error"]["code"], "output_exists");
    let (code, missing) = call(&[
        "simulate",
        "render",
        directory.to_str().unwrap(),
        "--supports",
        "removed",
    ]);
    assert_eq!(code, 2);
    assert_eq!(missing["error"]["code"], "missing_file");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn simulator_commands_and_refusals_have_one_json_envelope() {
    let (code, caps) = call(&["capabilities"]);
    assert_eq!(code, 0);
    assert!(
        caps["commands"]
            .as_array()
            .unwrap()
            .contains(&json!("simulate"))
    );
    let arguments = caps["arguments"]["simulate"].as_array().unwrap();
    assert!(arguments.iter().any(|arg| {
        arg["flags"]
            .as_array()
            .is_some_and(|flags| flags.contains(&json!("--json")))
    }));
    assert!(
        arguments.iter().any(
            |arg| arg["choices"]
                .as_array()
                .is_some_and(|choices| choices.contains(&json!("run"))
                    && choices.contains(&json!("self-test")))
        )
    );
    let (code, missing) = call(&["simulate"]);
    assert_eq!(code, 2);
    assert_eq!(missing["error"]["code"], "missing_subcommand");
    let (code, missing) = call(&["simulate", "fit"]);
    assert_eq!(code, 2);
    assert_eq!(missing["error"]["code"], "missing_input");
    let (code, wrong) = call(&["simulate", "run", "--bad-flag"]);
    assert_eq!(code, 2);
    assert!(wrong["error"].is_object());
    assert!(wrong["recovery"].as_array().is_some_and(|x| !x.is_empty()));
}

#[test]
fn measurement_fit_and_analytic_self_test_use_native_commands() {
    let fixture: Value = serde_json::from_str(include_str!("sim_fit_fixture.json")).unwrap();
    let root = std::env::temp_dir().join(format!("3dp-sim-fit-cli-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let report = root.join("simulation.json");
    let measured = root.join("measured.json");
    fs::write(&report, fixture["report"].to_string()).unwrap();
    fs::write(&measured, fixture["measured"].to_string()).unwrap();
    let (code, fitted) = call(&[
        "simulate",
        "fit",
        report.to_str().unwrap(),
        "--measured",
        measured.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{fitted}");
    assert_eq!(
        fitted["fitted"]["compliance_scale"],
        fixture["expected"]["fitted"]["compliance_scale"]
    );
    assert!(
        fitted["calibration_toml"]
            .as_str()
            .unwrap()
            .contains("[simulation]")
    );
    let (code, checks) = call(&["simulate", "self-test"]);
    assert_eq!(code, 0, "{checks}");
    assert!(checks["self_test"]["checks"].as_u64().unwrap() > 0);
    assert_eq!(checks["self_test"]["failed"], json!([]));
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn render_dispatches_bounded_external_engine_and_records_exact_images() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("3dp-sim-render-cli-{}", uuid::Uuid::new_v4()));
    let bin = root.join("bin");
    let directory = root.join("simulation");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("print.mesh"), b"test mesh for fake renderer").unwrap();
    fs::write(
        directory.join("print-removed.mesh"),
        b"removed support mesh",
    )
    .unwrap();
    let mesh_sha = threedp_rs::evidence::digest(&directory.join("print.mesh")).unwrap();
    let removed_sha = threedp_rs::evidence::digest(&directory.join("print-removed.mesh")).unwrap();
    fs::write(
        directory.join("simulation.json"),
        json!({"slice_source":{"status":"verified","model":{"sha256":"other-model"}},
            "meshes":{"kept":{"sha256":mesh_sha},"removed":{"sha256":removed_sha}}})
        .to_string(),
    )
    .unwrap();
    let design = root.join("design.stl");
    fs::write(&design, b"different design").unwrap();
    let runner = bin.join("systemd-run");
    fs::write(
        &runner,
        b"#!/bin/sh\nwhile [ \"$1\" != env ]; do shift; done\nshift\nexec env \"$@\"\n",
    )
    .unwrap();
    let blender = bin.join("blender");
    fs::write(&blender,b"#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --output-dir ]; then shift; target=$1; break; fi\n  shift\ndone\nprintf 'fake image' > \"$target/iso.png\"\nprintf '{\"images\":[{\"path\":\"%s/iso.png\",\"view\":\"iso\",\"kind\":\"print\"}],\"design_alignment\":{\"extent_mismatch\":true}}' \"$target\" > \"$target/render.json\"\n").unwrap();
    for executable in [&runner, &blender] {
        fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let render = |state: &str, force: bool| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_threedp-rs"));
        command
            .args([
                "simulate",
                "render",
                directory.to_str().unwrap(),
                "--views",
                "iso",
                "--design",
                design.to_str().unwrap(),
                "--supports",
                state,
            ])
            .env("PATH", &path)
            .env("THREEDP_ENGINE_BLENDER", &blender);
        if force {
            command.arg("--force");
        }
        let process = command.output().unwrap();
        let body: Value = serde_json::from_slice(&process.stdout).unwrap();
        (process.status.code().unwrap(), body)
    };
    let (code, body) = render("kept", false);
    assert_eq!(code, 0, "{body}");
    assert_eq!(body["images"][0]["view"], "iso");
    assert_eq!(body["execution"]["exit_code"], 0);
    assert_eq!(body["design_source_status"], "different_asset");
    assert!(
        body["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning["code"] == "design_extent_mismatch")
    );
    let kept = directory.join("photo/kept/iso.png");
    assert!(kept.is_file());
    assert_eq!(body["supports"], "kept");
    assert_eq!(body["images"][0]["path"], json!(kept));
    assert!(std::path::Path::new(body["execution"]["log"].as_str().unwrap()).is_file());
    assert_eq!(render("kept", false).0, 5);
    let (code, removed) = render("removed", false);
    assert_eq!(code, 0, "{removed}");
    let removed_path = directory.join("photo/removed/iso.png");
    assert!(removed_path.is_file());
    assert_eq!(removed["frame_mesh"]["sha256"], mesh_sha);
    let saved: Value =
        serde_json::from_slice(&fs::read(directory.join("photo/removed/render.json")).unwrap())
            .unwrap();
    assert_eq!(saved["images"], removed["images"]);
    assert_eq!(saved["supports"], "removed");
    assert_eq!(saved["frame_mesh_sha256"], mesh_sha);
    let execution: Value = serde_json::from_slice(
        &fs::read(directory.join("photo/removed/blender-execution.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(execution["log"], removed["execution"]["log"]);

    // A successful forced render replaces only its state; a failed one retains it.
    fs::write(&kept, b"old kept image").unwrap();
    fs::write(&removed_path, b"keep removed image").unwrap();
    let (code, refreshed) = render("kept", true);
    assert_eq!(code, 0, "{refreshed}");
    assert_eq!(fs::read(&kept).unwrap(), b"fake image");
    assert_eq!(fs::read(&removed_path).unwrap(), b"keep removed image");
    fs::write(&blender, b"#!/bin/sh\nexit 1\n").unwrap();
    let (code, failed) = render("kept", true);
    assert_eq!(code, 4, "{failed}");
    assert_eq!(failed["error"]["code"], "engine_failed");
    assert_eq!(fs::read(&kept).unwrap(), b"fake image");
    assert_eq!(fs::read(&removed_path).unwrap(), b"keep removed image");

    // Changed input is refused before touching either successful render.
    fs::write(directory.join("print.mesh"), b"changed mesh").unwrap();
    let (code, changed) = render("removed", true);
    assert_eq!(code, 5, "{changed}");
    assert_eq!(changed["error"]["code"], "artifact_changed");
    assert_eq!(fs::read(&removed_path).unwrap(), b"keep removed image");
    fs::remove_dir_all(root).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn preview_passes_region_context_and_ambient_into_the_physical_run() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("3dp-preview-cli-{}", uuid::Uuid::new_v4()));
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let runner = bin.join("systemd-run");
    fs::write(
        &runner,
        b"#!/bin/sh\nwhile [ \"$1\" != env ]; do shift; done\nshift\nexec env \"$@\"\n",
    )
    .unwrap();
    let blender = bin.join("blender");
    fs::write(&blender, b"#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = --output-dir ]; then shift; target=$1; break; fi\n  shift\ndone\nprintf 'preview image' > \"$target/iso.png\"\nprintf '{\"images\":[{\"path\":\"%s/iso.png\",\"view\":\"iso\",\"kind\":\"printed\"}]}' \"$target\" > \"$target/render.json\"\n").unwrap();
    for executable in [&runner, &blender] {
        fs::set_permissions(executable, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let context = root.join("context.json");
    fs::write(&context, "{}").unwrap();
    let design = root.join("design.stl");
    fs::write(&design, b"solid design\nendsolid design\n").unwrap();
    let output = root.join("sim");
    let source = format!(
        "{}/tests/fixtures/sim_simple.gcode",
        env!("CARGO_MANIFEST_DIR")
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let process = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args([
            "simulate",
            "preview",
            &source,
            "--design",
            design.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--region",
            "0,0,0,11,1,1",
            "--context",
            context.to_str().unwrap(),
            "--ambient-c",
            "31",
            "--views",
            "iso",
        ])
        .env("PATH", path)
        .env("THREEDP_ENGINE_BLENDER", blender)
        .output()
        .unwrap();
    assert_eq!(
        process.status.code(),
        Some(0),
        "{}{}",
        String::from_utf8_lossy(&process.stdout),
        String::from_utf8_lossy(&process.stderr)
    );
    let report: Value =
        serde_json::from_slice(&fs::read(output.join("simulation.json")).unwrap()).unwrap();
    assert_eq!(report["conditions"]["ambient_c"], 31.0);
    assert_eq!(
        report["analysis"]["region_mm"],
        json!([[0.0, 0.0, 0.0], [11.0, 1.0, 1.0]])
    );
    assert_eq!(report["context"], json!({}));
    assert!(output.join("photo/kept/iso.png").is_file());
    fs::remove_dir_all(root).unwrap();
}
