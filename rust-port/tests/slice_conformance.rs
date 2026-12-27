#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use threedp_rs::{evidence, jobs, status};

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn setup(root: &Path) {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    executable(
        &bin.join("systemd-run"),
        "#!/bin/sh\nwhile [ \"$1\" != env ]; do shift; done\nshift\nexec env \"$@\"\n",
    );
    executable(
        &bin.join("qidi-fixture"),
        r#"#!/usr/bin/env python3
import json,os,sys,zipfile
from pathlib import Path
args=sys.argv[1:]
def value(flag):return args[args.index(flag)+1]
out=Path(value('--outputdir'));name=value('--export-3mf')
code='G90\nM83\nT0\nG92 E0\n; support_top_z_distance = 0.2\n'
for n in (1,2,3):
    x=10 if n==3 and os.environ.get('FAKE_FLOATING') else 0
    code+=f'; CHANGE_LAYER\n; LAYER_HEIGHT: 0.2\n; LINE_WIDTH: 0.4\nG1 X{x} Y0 Z{n*.2}\n; FEATURE: Outer wall\nG1 X{x+2} Y0 E.1\n'
(out/'plate_1.gcode').write_text(code)
result={'return_code':0,'sliced_plates':[{'id':1,'total_predication':1800,'main_predication':900,
    'filament_change_times':0,'feature_type_times':{'Flush':100,'Prime tower':200},
    'filaments':[{'id':1,'total_used_g':10,'main_used_g':9}],
    'warning_message':'','objects':[{'bbox':[0,0,0,2,1,.6]}]}]}
(out/'result.json').write_text(json.dumps(result))
with zipfile.ZipFile(out/name,'w') as archive:
    archive.writestr('Metadata/plate_1.gcode',code.encode())
    archive.writestr('Metadata/project_settings.config',json.dumps({'nozzle_diameter':[0.4],'layer_height':'0.2'}))
"#,
    );
    let job = root.join("job");
    fs::create_dir(&job).unwrap();
    let mesh = job.join("model.stl");
    fs::write(&mesh, b"controlled slice source").unwrap();
    let mesh_ref = evidence::artifact(&mesh).unwrap();
    evidence::write_json(
        &job.join("job.json"),
        &json!({
            "schema":"3dp/job/1", "height_mm":10, "source":mesh_ref,
            "origin":"mesh", "references":{}, "palette":[{"name":"white","hex":"#F5F5F2"}]
        }),
    )
    .unwrap();
    let source_sha = mesh_ref.sha256.clone();
    for name in ["inspection", "export_check"] {
        evidence::write_json(
            &job.join(format!("{name}.json")),
            &json!({
                "ok":true,"source_sha256":source_sha
            }),
        )
        .unwrap();
    }
    let mut candidate = json!({
        "id":"0001-import", "mesh":mesh_ref, "checks_passed":true,
        "inspection":evidence::artifact(&job.join("inspection.json")).unwrap(),
        "export_check":evidence::artifact(&job.join("export_check.json")).unwrap(),
        "summary":{"checks":{"bbox_mm":[2,1,10]}}
    });
    candidate["check_dependencies"] =
        jobs::bind(&status::check_inputs(&candidate, &json!(10)).unwrap()).unwrap();
    evidence::Attempt::begin(&job, "import", json!({}))
        .unwrap()
        .run(|_, record| {
            record["candidate"] = candidate;
            record["ok"] = json!(true);
            Ok(())
        })
        .unwrap();
}

fn run(binary: &Path, root: &Path, name: &str, floating: bool) -> (i32, Value) {
    let bin = root.join("bin");
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let output = Command::new(binary)
        .current_dir(root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("QIDI_STUDIO", bin.join("qidi-fixture"))
        .env("FAKE_FLOATING", if floating { "1" } else { "" })
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .args(["slice", name, "--filament", "white"])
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
fn offline_slice_uses_rust_path_and_foundation_audits() {
    let root = std::env::temp_dir().join(format!("3dp-rs-slice-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    setup(&root);
    let binary = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let (rust_code, rust) = run(binary, &root, "job", false);
    assert_eq!(rust_code, 0, "{rust}");
    assert_eq!(rust["slice"]["runtime"], "rust");
    assert_eq!(rust["slice"]["candidate_id"], "0001-import");
    assert_eq!(rust["slice"]["mode"], "single");
    assert_eq!(rust["slice"]["filaments"], json!(["white"]));
    assert_eq!(rust["slice"]["spatially_verified"], false);
    assert_eq!(rust["slice"]["nozzle_mm"], 0.4);
    assert_eq!(rust["slice"]["physically_verified"], false);
    assert!(rust["slice"]["project"]["sha256"].is_string());
    {
        let attempt = root.join("job/attempts/0002-slice");
        let record: Value =
            serde_json::from_slice(&fs::read(attempt.join("result.json")).unwrap()).unwrap();
        assert_eq!(record["state"], "completed");
        let coverage: Value =
            serde_json::from_slice(&fs::read(attempt.join("support-coverage.json")).unwrap())
                .unwrap();
        assert_eq!(coverage["status"], "pass");
        assert_eq!(coverage["complete"], true);
        let paths: Value =
            serde_json::from_slice(&fs::read(attempt.join("toolpaths.json")).unwrap()).unwrap();
        assert_eq!(paths["complete_explicit_paths"], true);
    }
    let status = Command::new(Path::new(env!("CARGO_BIN_EXE_threedp-rs")))
        .current_dir(&root)
        .env("QIDI_STUDIO", root.join("bin/qidi-fixture"))
        .args(["status", "job"])
        .output()
        .unwrap();
    assert_eq!(
        status.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        status["latest_slice"]["sha256"],
        rust["slice"]["project"]["sha256"]
    );
    let (rust_code, rust) = run(binary, &root, "job", true);
    assert_eq!(rust_code, 1, "{rust}");
    assert_eq!(rust["error"]["code"], "model_island_foundations");
    {
        let attempt = root.join("job/attempts/0003-slice");
        let record: Value =
            serde_json::from_slice(&fs::read(attempt.join("result.json")).unwrap()).unwrap();
        assert_eq!(record["state"], "failed");
        assert!(record.get("slice").is_none());
        let coverage: Value =
            serde_json::from_slice(&fs::read(attempt.join("support-coverage.json")).unwrap())
                .unwrap();
        assert_eq!(coverage["status"], "failed");
        assert_eq!(coverage["findings"][0]["layer"], 3);
    }
    fs::remove_dir_all(root).unwrap();
}
