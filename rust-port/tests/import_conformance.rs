#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn fixture() -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("3dp-rs-import-{}", uuid::Uuid::new_v4()));
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    executable(
        &bin.join("systemd-run"),
        "#!/bin/sh\nwhile [ \"$1\" != env ]; do shift; done\nshift\nexec env \"$@\"\n",
    );
    let blender = bin.join("blender-fixture");
    executable(
        &blender,
        r#"#!/usr/bin/env python3
import hashlib,json,os,pathlib,shutil,sys
args=sys.argv[sys.argv.index('--')+1:]
def value(flag):return args[args.index(flag)+1]
if '--out-stl' in args:
    source=pathlib.Path(value('--in'))
    shutil.copyfile(source,value('--out-stl'))
    pathlib.Path(value('--report')).write_text(json.dumps({'source_transform':{'scale':1.0,'translation_mm':[0.0,0.0,0.0]}}))
else:
    source=pathlib.Path(value('--source'))
    out=pathlib.Path(value('--out-dir'));out.mkdir()
    sha=hashlib.sha256(source.read_bytes()).hexdigest()
    if '--normalize' in args:
        shutil.copyfile(source,out/'normalized.stl')
        report={'source_transform':{'scale':1.0,'translation_mm':[0.0,0.0,0.0]}}
    else:
        report={'source_sha256':sha,'ok':os.environ.get('FAKE_INSPECTION_OK','1')!='0','checks':{'bbox_mm':[10,20,100],
                'thickness_diagnostics':{'sampled':1}},'gates':{'manifold':True}}
    (out/'inspection.json').write_text(json.dumps(report))
"#,
    );
    let checker = bin.join("mesh-python-fixture");
    executable(
        &checker,
        r#"#!/usr/bin/env python3
import hashlib,json,os,pathlib,shutil,sys
args=sys.argv[1:]
def value(flag):return args[args.index(flag)+1]
source=pathlib.Path(value('--source'))
if 'repair_surface.py' in args[0]:
    out=pathlib.Path(value('--out-dir'));out.mkdir()
    shutil.copyfile(source,out/'surface.stl')
    identity=[[1.0,0.0,0.0,0.0],[0.0,1.0,0.0,0.0],[0.0,0.0,1.0,0.0],[0.0,0.0,0.0,1.0]]
    (out/'repair.json').write_text(json.dumps({'ok':os.environ.get('FAKE_REPAIR_OK','1')!='0','source_to_stl_matrix':identity}))
elif '--out-dir' in args:
    out=pathlib.Path(value('--out-dir'));out.mkdir()
    shutil.copyfile(source,out/'smoothed.stl')
    (out/'smooth.json').write_text(json.dumps({'ok':True,'source_sha256':hashlib.sha256(source.read_bytes()).hexdigest()}))
else:
    report={'source_sha256':hashlib.sha256(source.read_bytes()).hexdigest(),
            'ok':True,'gates':{'self_intersections':True}}
    pathlib.Path(value('--report')).write_text(json.dumps(report))
"#,
    );
    let mesh = root.join("original.stl");
    fs::write(&mesh, b"controlled mesh fixture").unwrap();
    (root, bin, blender, checker)
}

fn run(
    binary: &Path,
    root: &Path,
    bin: &Path,
    blender: &Path,
    checker: &Path,
    mesh: &Path,
    job_name: &str,
) -> (i32, Value) {
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.to_path_buf()];
    paths.extend(std::env::split_paths(&path));
    let output = Command::new(binary)
        .current_dir(root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("THREEDP_ENGINE_BLENDER", blender)
        .env("THREEDP_INTERPRETER_MESH", checker)
        .env(
            "THREEDP_INTERPRETER_CAD",
            bin.join("cad-interpreter-not-present"),
        )
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .args(["import", "--job"])
        .arg(job_name)
        .args(["--mesh"])
        .arg(mesh)
        .args(["--height-mm", "100", "--palette", "white:#F5F5F2"])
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
}

#[test]
fn import_mesh_runs_bounded_external_engines_and_matches_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, checker) = fixture();
    let mesh = root.join("original.stl");
    let (python_code, python) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "python-job",
    );
    let (rust_code, rust) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "rust-job",
    );
    assert_eq!((python_code, rust_code), (0, 0));
    assert_eq!(rust["candidate"]["id"], python["candidate"]["id"]);
    assert_eq!(
        rust["candidate"]["mesh"]["sha256"],
        python["candidate"]["mesh"]["sha256"]
    );
    assert_eq!(
        rust["candidate"]["checks_passed"],
        python["candidate"]["checks_passed"]
    );
    assert_eq!(rust["candidate"]["summary"], python["candidate"]["summary"]);
    assert_eq!(rust["next"], python["next"]);
    for (job, body) in [("python-job", &python), ("rust-job", &rust)] {
        let directory = root.join(job);
        let spec: Value =
            serde_json::from_slice(&fs::read(directory.join("job.json")).unwrap()).unwrap();
        let record: Value = serde_json::from_slice(
            &fs::read(directory.join("attempts/0001-import/result.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(spec["schema"], "3dp/job/1");
        assert_eq!(record["state"], "completed");
        assert_eq!(record["candidate"]["id"], body["candidate"]["id"]);
        assert_eq!(
            record["candidate"]["check_dependencies"]["schema"],
            "3dp/dependencies/1"
        );
        for name in [
            "normalize-execution.json",
            "inspect-execution.json",
            "check-export-execution.json",
        ] {
            assert!(directory.join("attempts/0001-import").join(name).is_file());
        }
    }
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let status = |binary: &Path| {
        let output = Command::new(binary)
            .current_dir(&root)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("THREEDP_ENGINE_BLENDER", &blender)
            .env("THREEDP_INTERPRETER_MESH", &checker)
            .arg("status")
            .arg(root.join("rust-job"))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let python_status = status(&repo.join("3dp"));
    let rust_status = status(Path::new(env!("CARGO_BIN_EXE_threedp-rs")));
    for key in ["candidate", "checks_stale_reason", "next", "selected"] {
        assert_eq!(rust_status[key], python_status[key], "{key}");
    }
    let (python_code, python) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "python-job",
    );
    let (rust_code, rust) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "rust-job",
    );
    assert_eq!((python_code, rust_code), (5, 5));
    assert_eq!(rust["error"]["code"], python["error"]["code"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn engine_failure_retains_failed_import_attempt() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, _blender, checker) = fixture();
    let failing = bin.join("blender-failing");
    executable(&failing, "#!/bin/sh\nexit 9\n");
    let mesh = root.join("original.stl");
    let (python_code, python) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &failing,
        &checker,
        &mesh,
        "python-failed",
    );
    let (rust_code, rust) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &failing,
        &checker,
        &mesh,
        "rust-failed",
    );
    assert_eq!((python_code, rust_code), (4, 4));
    assert_eq!(rust["error"]["code"], python["error"]["code"]);
    for name in ["python-failed", "rust-failed"] {
        let record: Value = serde_json::from_slice(
            &fs::read(root.join(name).join("attempts/0001-import/result.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "failed");
        assert_eq!(record["error"]["code"], "engine_failed");
        assert!(
            root.join(name)
                .join("attempts/0001-import/normalize-execution.json")
                .is_file()
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn completed_generation_import_preserves_sources_and_anatomical_views() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, checker) = fixture();
    let geometry = root.join("geometry_0001.glb");
    let textured = root.join("textured_0001.glb");
    let left = root.join("left.png");
    fs::write(&geometry, b"geometry fixture").unwrap();
    fs::write(&textured, b"textured fixture").unwrap();
    fs::write(&left, b"left camera image").unwrap();
    let manifest = root.join("generation.json");
    let mut view = serde_json::to_value(threedp_rs::evidence::artifact(&left).unwrap()).unwrap();
    view["view"] = Value::String("left".to_owned());
    let document = serde_json::json!({
        "schema":"3dp/1","command":"generate","ok":true,
        "reference_sides":"camera","inputs":[view],
        "outputs":[
            threedp_rs::evidence::artifact(&geometry).unwrap(),
            threedp_rs::evidence::artifact(&textured).unwrap()
        ]
    });
    fs::write(&manifest, serde_json::to_vec(&document).unwrap()).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let run = |binary: &Path, job: &str| {
        let result = Command::new(binary)
            .current_dir(&root)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("THREEDP_ENGINE_BLENDER", &blender)
            .env("THREEDP_INTERPRETER_MESH", &checker)
            .args(["import", "--job"])
            .arg(root.join(job))
            .arg("--from-generation")
            .arg(&manifest)
            .args(["--height-mm", "100"])
            .output()
            .unwrap();
        assert!(
            result.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        (
            result.status.code(),
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        )
    };
    let (python_code, python) = run(&repo.join("3dp"), "python-generation");
    let (rust_code, rust) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rust-generation",
    );
    assert_eq!((python_code, rust_code), (Some(0), Some(0)));
    assert_eq!(
        rust["candidate"]["mesh"]["sha256"],
        python["candidate"]["mesh"]["sha256"]
    );
    let py_spec: Value =
        serde_json::from_slice(&fs::read(root.join("python-generation/job.json")).unwrap())
            .unwrap();
    let rs_spec: Value =
        serde_json::from_slice(&fs::read(root.join("rust-generation/job.json")).unwrap()).unwrap();
    for key in ["source", "colour_source", "generation", "source_provenance"] {
        assert_eq!(rs_spec[key]["sha256"], py_spec[key]["sha256"], "{key}");
    }
    assert_eq!(
        rs_spec["references"]["right"]["sha256"],
        py_spec["references"]["right"]["sha256"]
    );
    assert!(rs_spec["references"].get("left").is_none());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_mesh_and_cad_interpreters_keep_unchecked_candidate() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, _checker) = fixture();
    let missing = bin.join("interpreter-does-not-exist");
    let mesh = root.join("original.stl");
    let (python_code, python) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &blender,
        &missing,
        &mesh,
        "python-missing",
    );
    let (rust_code, rust) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &blender,
        &missing,
        &mesh,
        "rust-missing",
    );
    assert_eq!((python_code, rust_code), (0, 0));
    assert_eq!(rust["candidate"]["checks_passed"], false);
    assert_eq!(
        rust["candidate"]["mesh"]["sha256"],
        python["candidate"]["mesh"]["sha256"]
    );
    for name in ["python-missing", "rust-missing"] {
        let record: Value = serde_json::from_slice(
            &fs::read(root.join(name).join("attempts/0001-import/result.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "completed");
        assert_eq!(record["candidate"]["checks_passed"], false);
        let export: Value = serde_json::from_slice(
            &fs::read(
                root.join(name)
                    .join("attempts/0001-import/export-check.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(export["status"], "unavailable");
        assert!(export["gates"]["independent_export"].is_null());
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn inspect_rechecks_current_candidate_and_retains_failed_gate() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, checker) = fixture();
    let mesh = root.join("original.stl");
    let (py_code, _) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "py-job",
    );
    let (rs_code, _) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "rs-job",
    );
    assert_eq!((py_code, rs_code), (0, 0));
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let inspect = |binary: &Path, job: &str, pass: bool| {
        let result = Command::new(binary)
            .current_dir(&root)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("THREEDP_ENGINE_BLENDER", &blender)
            .env("THREEDP_INTERPRETER_MESH", &checker)
            .env("FAKE_INSPECTION_OK", if pass { "1" } else { "0" })
            .arg("inspect")
            .arg(root.join(job))
            .output()
            .unwrap();
        assert!(
            result.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        (
            result.status.code(),
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        )
    };
    for (pass, expected_code, state) in [
        (true, Some(0), "completed"),
        (false, Some(1), "needs_attention"),
    ] {
        let (py_code, python) = inspect(&repo.join("3dp"), "py-job", pass);
        let (rs_code, rust) = inspect(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), "rs-job", pass);
        assert_eq!((py_code, rs_code), (expected_code, expected_code));
        assert_eq!(
            rust["candidate"]["checks_passed"],
            python["candidate"]["checks_passed"]
        );
        assert_eq!(rust["candidate"]["summary"], python["candidate"]["summary"]);
        assert_eq!(rust["error"]["code"], python["error"]["code"]);
        let attempt = if pass { "0002-inspect" } else { "0003-inspect" };
        for job in ["py-job", "rs-job"] {
            let record: Value = serde_json::from_slice(
                &fs::read(
                    root.join(job)
                        .join("attempts")
                        .join(attempt)
                        .join("result.json"),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(record["state"], state);
            assert_eq!(record["selected_candidate"]["id"], "0001-import");
        }
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn smooth_creates_descendant_and_refuses_invalid_bounds() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, checker) = fixture();
    let mesh = root.join("original.stl");
    let (py_code, _) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "py-job",
    );
    let (rs_code, _) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "rs-job",
    );
    assert_eq!((py_code, rs_code), (0, 0));
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let smooth = |binary: &Path, job: &str, valid: bool| {
        let mut command = Command::new(binary);
        command
            .current_dir(&root)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("THREEDP_ENGINE_BLENDER", &blender)
            .env("THREEDP_INTERPRETER_MESH", &checker)
            .arg("smooth")
            .arg(root.join(job))
            .arg("--box");
        if valid {
            command.args(["0", "0", "0", "1", "1", "1"]);
        } else {
            command.args(["0", "0", "0", "0", "1", "1"]);
        }
        let result = command.output().unwrap();
        assert!(
            result.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        (
            result.status.code(),
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        )
    };
    let (py_code, python) = smooth(&repo.join("3dp"), "py-job", true);
    let (rs_code, rust) = smooth(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), "rs-job", true);
    assert_eq!((py_code, rs_code), (Some(0), Some(0)));
    assert_eq!(rust["candidate"]["id"], python["candidate"]["id"]);
    assert_eq!(
        rust["candidate"]["mesh"]["sha256"],
        python["candidate"]["mesh"]["sha256"]
    );
    let py_record: Value = serde_json::from_slice(
        &fs::read(root.join("py-job/attempts/0002-smooth/result.json")).unwrap(),
    )
    .unwrap();
    let rs_record: Value = serde_json::from_slice(
        &fs::read(root.join("rs-job/attempts/0002-smooth/result.json")).unwrap(),
    )
    .unwrap();
    for key in ["parent", "source_matrix"] {
        assert_eq!(
            rs_record["candidate"][key], py_record["candidate"][key],
            "{key}"
        );
    }
    assert_eq!(
        rs_record["candidate"]["parent_mesh"]["sha256"],
        py_record["candidate"]["parent_mesh"]["sha256"]
    );
    let (py_code, python) = smooth(&repo.join("3dp"), "py-job", false);
    let (rs_code, rust) = smooth(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), "rs-job", false);
    assert_eq!((py_code, rs_code), (Some(2), Some(2)));
    assert_eq!(rust["error"]["code"], python["error"]["code"]);
    for job in ["py-job", "rs-job"] {
        let record: Value = serde_json::from_slice(
            &fs::read(root.join(job).join("attempts/0003-smooth/result.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "failed");
        assert_eq!(record["error"]["code"], "invalid_box");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn repair_preserves_policy_and_open_surface_failure() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, checker) = fixture();
    let mesh = root.join("original.stl");
    let (py_code, _) = run(
        &repo.join("3dp"),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "py-job",
    );
    let (rs_code, _) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        &root,
        &bin,
        &blender,
        &checker,
        &mesh,
        "rs-job",
    );
    assert_eq!((py_code, rs_code), (0, 0));
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let repair = |binary: &Path, job: &str, open: bool, invalid: bool| {
        let mut command = Command::new(binary);
        command
            .current_dir(&root)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("THREEDP_ENGINE_BLENDER", &blender)
            .env("THREEDP_INTERPRETER_MESH", &checker)
            .env("FAKE_REPAIR_OK", if open { "0" } else { "1" })
            .arg("repair")
            .arg(root.join(job))
            .args(["--dilation-mm", "0"]);
        if invalid {
            command.args(["--remesh-mm", "0.3"]);
        }
        let result = command.output().unwrap();
        assert!(
            result.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        (
            result.status.code(),
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        )
    };
    let (py_code, python) = repair(&repo.join("3dp"), "py-job", false, false);
    let (rs_code, rust) = repair(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rs-job",
        false,
        false,
    );
    assert_eq!((py_code, rs_code), (Some(0), Some(0)));
    assert_eq!(rust["candidate"]["id"], python["candidate"]["id"]);
    assert_eq!(
        rust["candidate"]["mesh"]["sha256"],
        python["candidate"]["mesh"]["sha256"]
    );
    assert_eq!(rust["candidate"]["summary"], python["candidate"]["summary"]);
    let py_record: Value = serde_json::from_slice(
        &fs::read(root.join("py-job/attempts/0002-repair/result.json")).unwrap(),
    )
    .unwrap();
    let rs_record: Value = serde_json::from_slice(
        &fs::read(root.join("rs-job/attempts/0002-repair/result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        rs_record["candidate"]["source_matrix"],
        py_record["candidate"]["source_matrix"]
    );
    assert_eq!(rs_record["parameters"], py_record["parameters"]);
    let (py_code, python) = repair(&repo.join("3dp"), "py-job", true, false);
    let (rs_code, rust) = repair(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rs-job",
        true,
        false,
    );
    assert_eq!((py_code, rs_code), (Some(1), Some(1)));
    assert_eq!(rust["error"]["code"], python["error"]["code"]);
    for job in ["py-job", "rs-job"] {
        let attempt = root.join(job).join("attempts/0003-repair");
        let record: Value =
            serde_json::from_slice(&fs::read(attempt.join("result.json")).unwrap()).unwrap();
        assert_eq!(record["state"], "failed");
        assert_eq!(record["error"]["code"], "open_repair");
        assert!(!attempt.join("prepare-execution.json").exists());
    }
    let (py_code, python) = repair(&repo.join("3dp"), "py-job", false, true);
    let (rs_code, rust) = repair(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rs-job",
        false,
        true,
    );
    assert_eq!((py_code, rs_code), (Some(2), Some(2)));
    assert_eq!(rust["error"]["code"], python["error"]["code"]);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn recipe_bound_import_and_repair_match_python_evidence() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let (root, bin, blender, checker) = fixture();
    let mesh = root.join("original.stl");
    let asset_path = root.join("asset.json");
    fs::write(&asset_path, b"{}\n").unwrap();
    let asset = threedp_rs::evidence::artifact(&asset_path).unwrap();
    let example = json!({
        "schema":"3dp/recipe/1","name":"example",
        "references":[{"name":"front","direction":"-Y","image":asset}],
        "size":{"height_mm":100,"tolerance_mm":0.5},
        "construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":[
            {"name":"pink","display_rgb":"#FFC0CB"},
            {"name":"purple","display_rgb":"#833BCC"},
            {"name":"white","display_rgb":"#FFFFFF"},
            {"name":"black","display_rgb":"#000000"},
            {"name":"glow","display_rgb":"#DAFF80"}
        ],
        "regions":[{"name":"front_band","material":"pink","intent":"Front surface; select after reconstruction"}],
        "protected_features":[{"name":"outline","kind":"geometry","intent":"Preserve the supplied silhouette"}],
        "bed":{"floor_cut_mm":0},
        "repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.25,"closing_steps":0,"remesh_mm":null,"rescale_input":false},
        "text":[],"process":{"nozzle_mm":0.4,"printer_profile":asset,"process_profile":asset},
        "filaments":{"pink":asset,"purple":asset,"white":asset,"black":asset,"glow":asset},
        "output":{"mode":"white","filament":"white"},
        "budgets":{"max_iterations":3,"max_generations":1,"timeout_s":1800,"memory_gib":8,"disk_gib":10}
    });
    let recipe = root.join("recipe.json");
    fs::write(&recipe, serde_json::to_vec(&example).unwrap()).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    let run = |binary: &Path, job: &str, verb: &str, extra: &[&str]| {
        let mut command = Command::new(binary);
        command
            .current_dir(&root)
            .env("PATH", std::env::join_paths(&paths).unwrap())
            .env("THREEDP_ENGINE_BLENDER", &blender)
            .env("THREEDP_INTERPRETER_MESH", &checker)
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .arg(verb);
        if verb == "import" {
            command
                .arg("--job")
                .arg(root.join(job))
                .arg("--mesh")
                .arg(&mesh)
                .args(["--height-mm", "100"]);
        } else {
            command.arg(root.join(job));
        }
        command.arg("--recipe").arg(&recipe).args(extra);
        let output = command.output().unwrap();
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        (
            output.status.code(),
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        )
    };
    let (py_code, py) = run(&repo.join("3dp"), "py-job", "import", &[]);
    let (rs_code, rs) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rs-job",
        "import",
        &[],
    );
    assert_eq!(
        (py_code, rs_code),
        (Some(0), Some(0)),
        "python={py} rust={rs}"
    );
    let py_spec: Value =
        serde_json::from_slice(&fs::read(root.join("py-job/job.json")).unwrap()).unwrap();
    let rs_spec: Value =
        serde_json::from_slice(&fs::read(root.join("rs-job/job.json")).unwrap()).unwrap();
    for key in ["palette", "recipe"] {
        assert_eq!(rs_spec[key], py_spec[key], "{key}");
    }
    assert_eq!(
        rs_spec["references"]["front"]["sha256"],
        py_spec["references"]["front"]["sha256"]
    );
    let (py_code, py) = run(&repo.join("3dp"), "py-job", "repair", &[]);
    let (rs_code, rs) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rs-job",
        "repair",
        &[],
    );
    assert_eq!(
        (py_code, rs_code),
        (Some(0), Some(0)),
        "python={py} rust={rs}"
    );
    let py_record: Value = serde_json::from_slice(
        &fs::read(root.join("py-job/attempts/0002-repair/result.json")).unwrap(),
    )
    .unwrap();
    let rs_record: Value = serde_json::from_slice(
        &fs::read(root.join("rs-job/attempts/0002-repair/result.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rs_record["parameters"], py_record["parameters"]);
    assert_eq!(rs_record["recipe"], py_record["recipe"]);
    assert_eq!(rs["candidate"]["summary"], py["candidate"]["summary"]);
    let (py_code, py) = run(
        &repo.join("3dp"),
        "py-job",
        "repair",
        &["--smooth-mm", "0.1"],
    );
    let (rs_code, rs) = run(
        Path::new(env!("CARGO_BIN_EXE_threedp-rs")),
        "rs-job",
        "repair",
        &["--smooth-mm", "0.1"],
    );
    assert_eq!((py_code, rs_code), (Some(2), Some(2)));
    assert_eq!(rs["error"]["code"], py["error"]["code"]);
    for job in ["py-job", "rs-job"] {
        let record: Value = serde_json::from_slice(
            &fs::read(root.join(job).join("attempts/0003-repair/result.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "failed");
        assert_eq!(record["error"]["code"], "recipe_overrides");
    }
    fs::remove_dir_all(root).unwrap();
}
