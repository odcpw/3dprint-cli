use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, gcode: &Path, report: &Path, output: &Path) -> (i32, Value) {
    let response = Command::new(binary)
        .arg("path-view")
        .arg(gcode)
        .arg("--report")
        .arg(report)
        .arg("--output")
        .arg(output)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        response.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&response.stderr)
    );
    let mut value: Value = serde_json::from_slice(&response.stdout).unwrap();
    value.as_object_mut().unwrap().remove("meta");
    (response.status.code().unwrap(), value)
}

#[test]
fn layer_assets_are_bound_and_stale_reports_are_rejected() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-path-view-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let rust = root.join("threedp-rs");
    fs::copy(env!("CARGO_BIN_EXE_threedp-rs"), &rust).unwrap();
    let source = root.join("attempt");
    fs::create_dir_all(&source).unwrap();
    let gcode = source.join("plate_1.gcode");
    fs::write(&gcode,";LAYER:0\nG90\nM83\nT0\n;TYPE:Outer wall\nG1 Z0.2 F600\nG1 X10 Y10\nG1 X20 Y10 E1.0\nG1 X20 Y20 E1.0\n;LAYER:1\nG1 Z0.4\nG1 X20 Y30 E1.0\n").unwrap();
    let report = source.join("audit.json");
    fs::write(&report,serde_json::to_vec(&json!({
        "gcode":{"path":gcode,"sha256":threedp_rs::evidence::digest(&gcode).unwrap()},
        "implementation_sha256":threedp_rs::evidence::digest(&rust).unwrap(),
        "parser_sha256":threedp_rs::evidence::digest(&rust).unwrap(),
        "policy_sha256":threedp_rs::evidence::digest(&repo.join("profiles/thresholds-default.toml")).unwrap(),
        "findings":[],"unsupported_component_count":0,"complete":true,"status":"pass"
    })).unwrap()).unwrap();
    let rs = root.join("review");
    fs::create_dir_all(&rs).unwrap();
    let rs_out = rs.join("review.html");
    let (code, result) = run(&rust, &gcode, &report, &rs_out);
    assert_eq!(code, 0, "{result}");
    assert_eq!(result["complete"], true);
    assert_eq!(
        result["sources"][0]["sha256"],
        threedp_rs::evidence::digest(&gcode).unwrap()
    );
    assert_eq!(
        result["policy"]["sha256"],
        threedp_rs::evidence::digest(&repo.join("profiles/thresholds-default.toml")).unwrap()
    );
    let assets = fs::read_dir(rs.join("review-assets"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(assets.len(), 2);
    let mut segment_count = 0;
    for path in assets {
        let segments: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        segment_count += segments.as_array().unwrap().len();
    }
    assert_eq!(segment_count, 3);
    let html = fs::read_to_string(&rs_out).unwrap();
    assert!(html.contains("path-data") && html.contains("review-assets/0-00001.json"));
    let repeated = run(&rust, &gcode, &report, &rs_out);
    assert_eq!(repeated.0, 5);
    assert_eq!(fs::read_to_string(&rs_out).unwrap(), html);
    let mut stale: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
    stale["gcode"]["sha256"] = json!("0".repeat(64));
    fs::write(&report, serde_json::to_vec(&stale).unwrap()).unwrap();
    let stale_out = rs.join("stale.html");
    let refused = run(&rust, &gcode, &report, &stale_out);
    assert_eq!(refused.0, 5);
    assert!(!stale_out.exists());
    let native_out = rs.join("native.html");
    let native = Command::new(&rust)
        .arg("path-view")
        .arg(&gcode)
        .arg("--output")
        .arg(&native_out)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(
        native.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&native.stdout)
    );
    assert!(native_out.is_file());
    fs::remove_dir_all(root).unwrap();
}
