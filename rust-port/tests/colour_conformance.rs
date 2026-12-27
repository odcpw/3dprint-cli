use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn manual_colour_plan_matches_python_bytes_and_refusals() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let temp = std::env::temp_dir().join(format!("3dp-rs-colour-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let gcode = temp.join("part.gcode");
    fs::write(&gcode, "G90\nM83\nT0\nG92 E0\n").unwrap();
    let py_path = temp.join("plan-python.json");
    let rs_path = temp.join("plan-rust.json");
    let call = |binary: &Path, path: &Path, height: &str| {
        let output = Command::new(binary)
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .args(["colour", "plan"])
            .arg(&gcode)
            .args([
                "--first",
                "weiß",
                "--second",
                "lila",
                "--change-z",
                height,
                "--output",
            ])
            .arg(path)
            .output()
            .unwrap();
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            output.status.code().unwrap(),
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        )
    };
    let (py_code, py) = call(&repo.join("3dp"), &py_path, "0.4");
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &rs_path, "0.4");
    assert_eq!((py_code, rs_code), (0, 0));
    assert_eq!(rs["result"], py["result"]);
    assert_eq!(rs["report"]["sha256"], py["report"]["sha256"]);
    assert_eq!(fs::read(&rs_path).unwrap(), fs::read(&py_path).unwrap());
    let (py_code, py) = call(&repo.join("3dp"), &py_path, "0.4");
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &rs_path, "0.4");
    assert_eq!((py_code, rs_code), (2, 2));
    let expected = py["error"].to_string().replace(
        &py_path.display().to_string(),
        &rs_path.display().to_string(),
    );
    assert_eq!(rs["error"].to_string(), expected);
    let (py_code, py) = call(&repo.join("3dp"), &temp.join("bad-python.json"), "-1");
    let (rs_code, rs) = call(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &temp.join("bad-rust.json"),
        "-1",
    );
    assert_eq!((py_code, rs_code), (2, 2));
    assert_eq!(rs["error"], py["error"]);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn manual_colour_check_matches_python_layout_and_tamper_cases() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let temp = std::env::temp_dir().join(format!("3dp-rs-colour-check-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let header = "G90\nM83\nT0\nG92 E0\n; support_top_z_distance = 0.2\n";
    let layer = |z: f64| {
        format!(
            "; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\n; FEATURE: Outer wall\nG1 X0 Y0 Z{z}\nG1 X2 Y0 E.1\n"
        )
    };
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    for (name, middle, expected_code) in [
        ("valid", "PAUSE\n", 0),
        ("missing", "", 1),
        ("extra", "PAUSE\nPAUSE\n", 1),
        ("misplaced", "M600\n", 0),
    ] {
        let gcode = temp.join(format!("{name}.gcode"));
        fs::write(
            &gcode,
            format!("{header}{}{middle}{}", layer(0.2), layer(0.4)),
        )
        .unwrap();
        let plan = temp.join(format!("{name}.json"));
        let result = Command::new(repo.join("3dp"))
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .args(["colour", "plan"])
            .arg(&gcode)
            .args([
                "--first",
                "white",
                "--second",
                "purple",
                "--change-z",
                "0.4",
                "--output",
            ])
            .arg(&plan)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(0));
        let check = |binary: &Path| {
            let output = Command::new(binary)
                .env("SOURCE_DATE_EPOCH", "1700000000")
                .args(["colour", "check"])
                .arg(&gcode)
                .arg(&plan)
                .output()
                .unwrap();
            assert!(
                output.stderr.is_empty(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            (
                output.status.code().unwrap(),
                serde_json::from_slice::<Value>(&output.stdout).unwrap(),
            )
        };
        let (py_code, py) = check(&repo.join("3dp"));
        let (rs_code, rs) = check(rust);
        assert_eq!((py_code, rs_code), (expected_code, expected_code), "{name}");
        assert_eq!(rs, py, "{name}");
        fs::write(
            &gcode,
            format!("{header}{}{middle}{};tampered\n", layer(0.2), layer(0.4)),
        )
        .unwrap();
        let (py_code, py) = check(&repo.join("3dp"));
        let (rs_code, rs) = check(rust);
        assert_eq!((py_code, rs_code), (5, 5), "{name}");
        assert_eq!(rs, py, "{name} tamper");
    }
    fs::remove_dir_all(temp).unwrap();
}
