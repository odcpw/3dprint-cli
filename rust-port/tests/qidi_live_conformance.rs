//! Opt-in real QIDI Studio checks. These slice synthetic fixtures and never contact the printer.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use threedp_rs::machine::MachineContext;
use threedp_rs::spatial;

fn enabled() -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    std::env::var_os("QIDI_LIVE_TEST_ROOT").map(PathBuf::from)
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_bounded(program: &str, args: &[String], seconds: u64) -> String {
    let output = Command::new("timeout")
        .arg("--kill-after=5s")
        .arg(format!("{seconds}s"))
        .arg(program)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn qidi_two_colours_survive_into_model_toolpaths() {
    let Some(root) = enabled() else { return };
    let repo = repository();
    let out = root.join("horizontal");
    assert!(!out.exists(), "Use a fresh QIDI_LIVE_TEST_ROOT");
    let script = repo.join("kernel/slice-q2.sh");
    let text = run_bounded(
        "bash",
        &[
            script.display().to_string(),
            repo.join("tests/fixtures/qidi-two-colour-cube.3mf")
                .display()
                .to_string(),
            out.display().to_string(),
            "process-0.16-optimal.json".into(),
            "filament-pla-pink.json;filament-pla-purple.json".into(),
        ],
        90,
    );
    let slicer: Value = serde_json::from_str(&text).unwrap();
    let ids = slicer["filaments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert!(ids.contains(&1) && ids.contains(&2));
    assert!(slicer["filament_changes"].as_u64().unwrap_or(0) >= 1);
    let report = spatial::analyze(
        &out.join("plate_1.gcode"),
        None,
        None,
        5_000_000,
        15_000_000,
        &script,
    )
    .unwrap();
    assert_eq!(
        report["complete_explicit_paths"], true,
        "{}",
        report["issues"]
    );
    let model = &report["model_by_tool"];
    for tool in ["0", "1"] {
        assert!(model[tool]["segments"].as_u64().unwrap_or(0) > 100);
        let lower = model[tool]["bounds_mm"][0][2].as_f64().unwrap();
        let upper = model[tool]["bounds_mm"][1][2].as_f64().unwrap();
        if tool == "0" {
            assert!(upper < 10.1);
        } else {
            assert!(lower > 9.9);
        }
    }
    fs::write(
        out.join("toolpath-evidence.json"),
        serde_json::to_vec_pretty(&json!({
            "model_extrusion_segments":{"0":model["0"]["segments"],"1":model["1"]["segments"]},
            "model_z_ranges":{"0":model["0"]["bounds_mm"],"1":model["1"]["bounds_mm"]},
            "physical_print_verified":false
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn qidi_diagonal_and_small_island_match_expected_tools() {
    let Some(root) = enabled() else { return };
    let repo = repository();
    let root = root.join("spatial");
    assert!(!root.exists(), "Use a fresh QIDI_LIVE_TEST_ROOT");
    fs::create_dir_all(&root).unwrap();
    let machine = MachineContext::from_process(&repo);
    let (candidates, _) = machine.candidates("engines", "blender", None).unwrap();
    let blender = candidates
        .iter()
        .find_map(|v| machine.present(v))
        .expect("Blender engine required for QIDI live fixture");
    let fixture = root.join("fixture");
    let blender_command = [
        "--factory-startup".into(),
        "-b".into(),
        "-t".into(),
        "4".into(),
        "--python-exit-code".into(),
        "1".into(),
        "--python".into(),
        repo.join("tests/make_spatial_colour_fixture.py")
            .display()
            .to_string(),
        "--".into(),
        fixture.display().to_string(),
    ];
    run_bounded(
        "systemd-run",
        [
            "--user".into(),
            "--wait".into(),
            "--pipe".into(),
            "--collect".into(),
            "-p".into(),
            "MemoryMax=2G".into(),
            "-p".into(),
            "MemorySwapMax=0".into(),
            "-p".into(),
            "RuntimeMaxSec=60".into(),
            "-p".into(),
            "LimitCORE=0".into(),
            "-p".into(),
            "TasksMax=64".into(),
            blender.display().to_string(),
        ]
        .into_iter()
        .chain(blender_command)
        .collect::<Vec<_>>()
        .as_slice(),
        80,
    );
    let script = repo.join("kernel/slice-q2.sh");
    let out = root.join("qidi");
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "120s", "bash"])
        .arg(&script)
        .arg(fixture.join("fixture.3mf"))
        .arg(&out)
        .arg(repo.join("profiles/qidi-q2/process-0.16-optimal.json"))
        .arg(format!(
            "{};{}",
            repo.join("profiles/qidi-q2/filament-pla-white.json")
                .display(),
            repo.join("profiles/qidi-q2/filament-pla-purple.json")
                .display()
        ))
        .env("ARRANGE", "0")
        .env("ENSURE_ON_BED", "0")
        .env("MACHINE", repo.join("profiles/qidi-q2/machine-q2-0.4.json"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let zones = json!({"schema":"3dp/toolpath-expectations/1","zones":[
        {"name":"purple above diagonal","box_mm":[[130,125,2],[144,125.7,19]],"halfspace":[1,0,1,147],"tool":1,"min_samples":100,"roles":["Outer wall"]},
        {"name":"white below diagonal","box_mm":[[132,125,1],[144,125.7,12]],"halfspace":[-1,0,-1,-143],"tool":0,"min_samples":100,"roles":["Outer wall"]},
        {"name":"isolated purple patch","box_mm":[[128.5,125,3.5],[129.5,125.7,4.5]],"tool":1,"min_samples":20,"roles":["Outer wall"]},
        {"name":"white beside patch","box_mm":[[126.5,125,3.5],[127.5,125.7,4.5]],"tool":0,"min_samples":20,"roles":["Outer wall"]}
    ]});
    let report = spatial::analyze(
        &out.join("plate_1.gcode"),
        Some(&zones),
        Some(&out.join("fixture.3mf")),
        5_000_000,
        15_000_000,
        &script,
    )
    .unwrap();
    assert_eq!(
        report["spatially_verified"], true,
        "{} {}",
        report["zones"], report["issues"]
    );
    let mut swapped = zones.clone();
    for zone in swapped["zones"].as_array_mut().unwrap() {
        zone["tool"] = json!(1 - zone["tool"].as_i64().unwrap());
    }
    let canary = spatial::analyze(
        &out.join("plate_1.gcode"),
        Some(&swapped),
        None,
        5_000_000,
        15_000_000,
        &script,
    )
    .unwrap();
    assert_eq!(canary["spatially_verified"], false);
    assert!(
        canary["zones"]
            .as_array()
            .unwrap()
            .iter()
            .all(|z| z["wrong_samples"].as_u64().unwrap_or(0) > 0)
    );
}
