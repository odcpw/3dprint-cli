#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run(binary: &Path, root: &Path, blender: &Path, checker: &Path, args: &[&str]) -> (i32, Value) {
    let path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![root.join("bin")];
    paths.extend(std::env::split_paths(&path));
    let output = Command::new(binary)
        .current_dir(root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("THREEDP_ENGINE_BLENDER", blender)
        .env("THREEDP_INTERPRETER_MESH", checker)
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .args(args)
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
fn primitive_patch_matches_python_and_refuses_changed_geometry() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-patch-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("bin")).unwrap();
    executable(
        &root.join("bin/systemd-run"),
        "#!/bin/sh\nwhile [ \"$1\" != env ]; do shift; done\nshift\nexec env \"$@\"\n",
    );
    let blender = root.join("bin/blender-fixture");
    executable(
        &blender,
        r#"#!/usr/bin/env python3
import hashlib,json,pathlib,shutil,sys
a=sys.argv[sys.argv.index('--')+1:]
def v(x):return a[a.index(x)+1]
if any('select_region.py' in x for x in sys.argv):
 s=pathlib.Path(v('--source'));o=pathlib.Path(v('--output'));o.mkdir()
 triangles=o/'triangles.json';triangles.write_text('[1,2,3]')
 preview=o/'preview.png';preview.write_bytes(b'controlled preview')
 def ref(p):return {'path':str(p),'sha256':hashlib.sha256(p.read_bytes()).hexdigest()}
 (o/'selection.json').write_text(json.dumps({'geometry_sha256':hashlib.sha256(s.read_bytes()).hexdigest(),
  'name':'face','inputs':{},'triangles':ref(triangles),'preview':ref(preview),'selected_faces':3}))
elif '--out-stl' in a:
 shutil.copyfile(v('--in'),v('--out-stl'))
 pathlib.Path(v('--report')).write_text(json.dumps({'source_transform':{'scale':1.0,'translation_mm':[0.0,0.0,0.0]}}))
else:
 s=pathlib.Path(v('--source'));o=pathlib.Path(v('--out-dir'));o.mkdir()
 if '--normalize' in a:
  shutil.copyfile(s,o/'normalized.stl');d={'source_transform':{'scale':1.0,'translation_mm':[0.0,0.0,0.0]}}
 else:
  d={'source_sha256':hashlib.sha256(s.read_bytes()).hexdigest(),'ok':True,'checks':{'bbox_mm':[10,20,100]},'gates':{'manifold':True}}
 (o/'inspection.json').write_text(json.dumps(d))
"#,
    );
    let checker = root.join("bin/mesh-fixture");
    executable(
        &checker,
        r#"#!/usr/bin/env python3
import hashlib,json,pathlib,shutil,sys
a=sys.argv[1:]
def v(x):return a[a.index(x)+1]
s=pathlib.Path(v('--source'))
if 'primitive_patch.py' in a[0]:
 o=pathlib.Path(v('--output'));o.mkdir()
 shutil.copyfile(s,o/'patched.stl')
 (o/'patch.json').write_text(json.dumps({'source_to_output_matrix':[[1,0,0,2],[0,1,0,0],[0,0,1,0],[0,0,0,1]]}))
else:
 pathlib.Path(v('--report')).write_text(json.dumps({'source_sha256':hashlib.sha256(s.read_bytes()).hexdigest(),'ok':True,'gates':{'self_intersections':True}}))
"#,
    );
    let mesh = root.join("mesh.stl");
    fs::write(&mesh, b"controlled mesh").unwrap();
    let mut generated = Vec::new();
    let mut selections = Vec::new();
    for (binary, name) in [(repo.join("3dp"), "python"), (rust.to_path_buf(), "rust")] {
        let mesh_path = mesh.display().to_string();
        let job = name.to_owned();
        let (code, imported) = run(
            &binary,
            &root,
            &blender,
            &checker,
            &[
                "import",
                "--job",
                &job,
                "--mesh",
                &mesh_path,
                "--height-mm",
                "100",
                "--palette",
                "white:#F5F5F2",
            ],
        );
        assert_eq!(code, 0, "{imported}");
        let request = root.join(format!("{name}-request.json"));
        let source_sha = imported["candidate"]["mesh"]["sha256"].as_str().unwrap();
        fs::write(
            &request,
            serde_json::to_vec(&json!({"schema":"3dp/primitive-patch/1",
            "geometry_sha256":source_sha,"kind":"cap","target":{"id":"test"}}))
            .unwrap(),
        )
        .unwrap();
        let request_path = request.display().to_string();
        let (code, patched) = run(
            &binary,
            &root,
            &blender,
            &checker,
            &["patch", &job, "--request", &request_path],
        );
        assert_eq!(code, 0, "{patched}");
        let record: Value = serde_json::from_slice(
            &fs::read(root.join(format!("{name}/attempts/0002-patch/result.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(record["candidate"]["source_matrix"][0][3], 2.0);
        assert_eq!(record["state"], "completed");
        let selection_request = root.join(format!("{name}-selection.json"));
        fs::write(
            &selection_request,
            serde_json::to_vec(&json!({
                "schema":"3dp/selection-request/1",
                "geometry_sha256":patched["candidate"]["mesh"]["sha256"],"name":"face"
            }))
            .unwrap(),
        )
        .unwrap();
        let selection_path = selection_request.display().to_string();
        let (code, selection) = run(
            &binary,
            &root,
            &blender,
            &checker,
            &["select-region", &job, "--request", &selection_path],
        );
        assert_eq!(code, 0, "{selection}");
        assert_eq!(selection["selection"]["selected_faces"], 3);
        let selection_record: Value = serde_json::from_slice(
            &fs::read(root.join(format!("{name}/attempts/0003-select-region/result.json")))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(selection_record["state"], "completed");
        selections.push(selection);
        let stale_selection = root.join(format!("{name}-stale-selection.json"));
        fs::write(
            &stale_selection,
            serde_json::to_vec(&json!({"schema":"3dp/selection-request/1",
                "geometry_sha256":"0".repeat(64),"name":"face"}))
            .unwrap(),
        )
        .unwrap();
        let stale_selection_path = stale_selection.display().to_string();
        let (code, refusal) = run(
            &binary,
            &root,
            &blender,
            &checker,
            &["select-region", &job, "--request", &stale_selection_path],
        );
        assert_eq!(code, 5, "{refusal}");
        assert_eq!(refusal["error"]["code"], "stale_selection");
        assert_eq!(
            refusal["attempt_directory"],
            root.join(format!("{name}/attempts/0004-select-region"))
                .display()
                .to_string()
        );
        generated.push(patched);
        let stale = root.join(format!("{name}-stale.json"));
        fs::write(
            &stale,
            serde_json::to_vec(&json!({"schema":"3dp/primitive-patch/1",
            "geometry_sha256":"0".repeat(64),"kind":"cap"}))
            .unwrap(),
        )
        .unwrap();
        let stale_path = stale.display().to_string();
        let (code, refusal) = run(
            &binary,
            &root,
            &blender,
            &checker,
            &["patch", &job, "--request", &stale_path],
        );
        assert_eq!(code, 5, "{refusal}");
        assert_eq!(refusal["error"]["code"], "patch_geometry");
    }
    assert_eq!(
        generated[0]["candidate"]["mesh"]["sha256"],
        generated[1]["candidate"]["mesh"]["sha256"]
    );
    assert_eq!(
        generated[0]["candidate"]["summary"],
        generated[1]["candidate"]["summary"]
    );
    assert_eq!(
        selections[0]["selection"]["name"],
        selections[1]["selection"]["name"]
    );
    assert_eq!(
        selections[0]["selection"]["geometry"]["sha256"],
        selections[1]["selection"]["geometry"]["sha256"]
    );
    fs::remove_dir_all(root).unwrap();
}
