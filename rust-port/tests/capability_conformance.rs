use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn call(binary: &Path, args: &[String]) -> (i32, Value) {
    let output: Output = Command::new(binary)
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1700000000")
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

fn root() -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "3dp-rs-capability-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&p).unwrap();
    p
}

#[test]
fn create_inspect_and_assess_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let temp = root();
    let process = temp.join("process.ini");
    fs::write(&process, "layer_height=0.2\n").unwrap();
    let profile_py = temp.join("profile-python.json");
    let profile_rs = temp.join("profile-rust.json");
    let init_args = |path: &Path| {
        vec![
            "capability".into(),
            "init".into(),
            "--output".into(),
            path.display().to_string(),
            "--printer".into(),
            "q2".into(),
            "--nozzle".into(),
            "0.4".into(),
            "--material".into(),
            "PLA".into(),
            "--plate".into(),
            "textured PEI".into(),
            "--process".into(),
            process.display().to_string(),
        ]
    };
    let (py_code, py_init) = call(&python, &init_args(&profile_py));
    let (rs_code, rs_init) = call(rust, &init_args(&profile_rs));
    assert_eq!((py_code, rs_code), (0, 0));
    assert_eq!(rs_init["result"], py_init["result"]);
    assert_eq!(rs_init["report"]["sha256"], py_init["report"]["sha256"]);
    assert_eq!(
        fs::read(&profile_rs).unwrap(),
        fs::read(&profile_py).unwrap()
    );
    assert_eq!(
        fs::read_to_string(&profile_py)
            .unwrap()
            .parse::<Value>()
            .unwrap(),
        fs::read_to_string(&profile_rs)
            .unwrap()
            .parse::<Value>()
            .unwrap()
    );
    for (label, profile) in [("python", &profile_py), ("rust", &profile_rs)] {
        let args = vec![
            "capability".into(),
            "inspect".into(),
            profile.display().to_string(),
        ];
        let (py_code, py) = call(&python, &args);
        let (rs_code, rs) = call(rust, &args);
        assert_eq!((py_code, rs_code), (1, 1), "{label}");
        assert_eq!(rs, py, "{label}");
    }
    let measurement = temp.join("measurement.json");
    let gcode = temp.join("coupon.gcode");
    fs::write(&measurement, "{\"wall_mm\":0.8}\n").unwrap();
    fs::write(&gcode, "G1 X1 E0.1\n").unwrap();
    let reference = threedp_rs::evidence::artifact(&measurement).unwrap();
    let measured_profile = temp.join("profile-measured.json");
    let mut measured = py_init["result"].clone();
    measured["limits"]["minimum_wall_mm"] = json!({
        "value":0.8,"trials":3,"observed":true,"method":"Measured coupon",
        "evidence":{
            "gcode":threedp_rs::evidence::artifact(&gcode).unwrap(),
            "measurement":reference,"observation":reference
        }
    });
    fs::write(&measured_profile, serde_json::to_vec(&measured).unwrap()).unwrap();
    let measured_args = vec![
        "capability".into(),
        "inspect".into(),
        measured_profile.display().to_string(),
    ];
    let (_, py) = call(&python, &measured_args);
    let (_, rs) = call(rust, &measured_args);
    assert_eq!(rs, py);
    assert_eq!(rs["checks"][0]["state"], "pass");
    fs::write(&measurement, "{\"wall_mm\":1.1}\n").unwrap();
    let (_, py) = call(&python, &measured_args);
    let (_, rs) = call(rust, &measured_args);
    assert_eq!(rs, py);
    assert_eq!(rs["checks"][0]["state"], "stale");
    let source = temp.join("part.stl");
    fs::write(&source, "mesh").unwrap();
    let requirements = temp.join("requirements.json");
    let mut req = json!({
        "schema":"3dp/feature-requirements/1",
        "source":threedp_rs::evidence::artifact(&source).unwrap(),
        "identity":py_init["result"]["identity"],
        "features":[{"name":"petal neck","requirements":{"minimum_stem_mm":0.9}}]
    });
    fs::write(&requirements, serde_json::to_vec(&req).unwrap()).unwrap();
    let args = vec![
        "capability".into(),
        "assess".into(),
        profile_py.display().to_string(),
        requirements.display().to_string(),
    ];
    let (py_code, py) = call(&python, &args);
    let (rs_code, rs) = call(rust, &args);
    assert_eq!((py_code, rs_code), (1, 1));
    assert_eq!(rs, py);
    req["identity"]["material"] = json!("PETG");
    fs::write(&requirements, serde_json::to_vec(&req).unwrap()).unwrap();
    let (py_code, py) = call(&python, &args);
    let (rs_code, rs) = call(rust, &args);
    assert_eq!((py_code, rs_code), (1, 1));
    assert_eq!(rs, py);
    fs::remove_dir_all(temp).unwrap();
}
