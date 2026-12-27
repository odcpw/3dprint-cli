use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(binary)
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1780000000")
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}
fn normalized(mut body: Value) -> Value {
    body.as_object_mut().unwrap().remove("meta");
    body
}
#[test]
fn board_handoff_matches_baseline_and_reexport_refusals() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let base = repo.join("plugin/skills/_shared/examples/kicad-frame");
    let project = base.to_str().unwrap();
    let step = base.join("kf-test-board.step");
    let dxf = base.join("kf-test-board-Edge_Cuts.dxf");
    let summary = base.join("frame-summary.json");
    let drc = base.join("drc_report.json");
    let inputs = [
        "board",
        "handoff",
        project,
        "--step",
        step.to_str().unwrap(),
        "--dxf",
        dxf.to_str().unwrap(),
        "--frame-summary",
        summary.to_str().unwrap(),
        "--drc-report",
        drc.to_str().unwrap(),
        "--dry-run",
    ];
    let py = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let (py_code, py_body) = run(&py, &inputs);
    let (rs_code, rs_body) = run(rust, &inputs);
    assert_eq!((py_code, rs_code), (0, 0));
    let mut py_body = normalized(py_body);
    let mut rs_body = normalized(rs_body);
    py_body.as_object_mut().unwrap().remove("warnings");
    rs_body.as_object_mut().unwrap().remove("warnings");
    assert_eq!(py_body, rs_body);
    let root = std::env::temp_dir().join(format!("3dp-rs-board-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let bad = root.join("bad.json");
    fs::write(&bad, b"{\"violations\":\"lots\"}").unwrap();
    let mut bad_args = inputs.to_vec();
    let index = bad_args
        .iter()
        .position(|a| *a == drc.to_str().unwrap())
        .unwrap();
    bad_args[index] = bad.to_str().unwrap();
    for binary in [&py, rust] {
        let (code, body) = run(binary, &bad_args);
        assert_eq!(code, 1, "{body}");
        assert_eq!(body["error"]["code"], "gate_failed");
        assert_eq!(body["round_trip_ok"], false);
    }
    let fresh = root.join("fresh.step");
    let text = fs::read_to_string(&step).unwrap();
    fs::write(
        &fresh,
        text.replace("2026-09-14T23:25:38", "2031-01-01T00:00:00"),
    )
    .unwrap();
    let verify = [
        "board",
        "handoff",
        project,
        "--step",
        step.to_str().unwrap(),
        "--verify-reexport",
        fresh.to_str().unwrap(),
    ];
    let (pc, pv) = run(&py, &verify);
    let (rc, rv) = run(rust, &verify);
    assert_eq!((pc, rc), (0, 0));
    assert_eq!(normalized(pv), normalized(rv));
    fs::write(
        &fresh,
        text.replace("2026-09-14T23:25:38", "2031-01-01T00:00:00")
            .replace(
                "CARTESIAN_POINT('',(0.,0.,0.))",
                "CARTESIAN_POINT('',(1.,0.,0.))",
            ),
    )
    .unwrap();
    let (pc, pv) = run(&py, &verify);
    let (rc, rv) = run(rust, &verify);
    assert_eq!((pc, rc), (1, 1));
    assert_eq!(pv["error"]["code"], "geometry_changed");
    assert_eq!(rv["error"]["code"], "geometry_changed");
    assert_eq!(pv["geometry_unchanged"], json!(false));
    assert_eq!(rv["geometry_unchanged"], json!(false));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn board_frame_uses_real_kicad_binding_without_touching_board() {
    let source = Path::new("<projects>/kf-test-board/kf-test-board.kicad_pcb");
    if !source.is_file() || !Path::new("/usr/bin/python3").is_file() {
        return;
    }
    let check = Command::new("/usr/bin/python3")
        .args(["-c", "import pcbnew"])
        .output()
        .unwrap();
    if !check.status.success() {
        return;
    }
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-board-frame-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let pcb = root.join("board.kicad_pcb");
    fs::copy(source, &pcb).unwrap();
    let before = threedp_rs::evidence::digest(&pcb).unwrap();
    let args = [
        "board",
        "frame",
        pcb.to_str().unwrap(),
        "--width",
        "60",
        "--height",
        "40",
        "--replace",
        "--dry-run",
    ];
    let (pc, pv) = run(&repo.join("3dp"), &args);
    let (rc, rv) = run(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &args);
    assert_eq!(pc, 0, "{pv}");
    assert_eq!(rc, 0, "{rv}");
    assert_eq!(pv["outline"], rv["outline"]);
    assert_eq!(threedp_rs::evidence::digest(&pcb).unwrap(), before);
    assert_eq!(rv["engine"]["exit_code"], 0);
    assert_eq!(rv["outline"]["width_mm"], 60.0);
    assert_eq!(rv["outline"]["height_mm"], 40.0);
    assert_eq!(rv["outline"]["closed"], true);
    assert_eq!(rv["dry_run"], true);
    fs::remove_dir_all(root).unwrap();
}
