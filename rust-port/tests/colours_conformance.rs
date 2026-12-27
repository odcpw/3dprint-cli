#![cfg(target_os = "linux")]

use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

fn executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
fn run(binary: &Path, root: &Path, blender: &Path, mesh: &Path, args: &[&str]) -> (i32, Value) {
    let mut paths = vec![root.join("bin")];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let out = Command::new(binary)
        .current_dir(root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("THREEDP_ENGINE_BLENDER", blender)
        .env("THREEDP_INTERPRETER_MESH", mesh)
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        out.status.code().unwrap(),
        serde_json::from_slice(&out.stdout).unwrap(),
    )
}

#[test]
fn initial_and_corrected_colour_regions_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-colours-{}", uuid::Uuid::new_v4()));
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
if any('regions.py' in x for x in sys.argv):
 out=pathlib.Path(v('--out-dir'));out.mkdir()
 if '--input-blend' in a:
  old=json.loads(pathlib.Path(v('--previous-report')).read_text());source_sha=old['source_sha256'];geometry_sha=old['geometry_sha256']
 else:
  source=pathlib.Path(v('--source'));geometry=pathlib.Path(v('--geometry'))
  source_sha=hashlib.sha256(source.read_bytes()).hexdigest();geometry_sha=hashlib.sha256(geometry.read_bytes()).hexdigest()
 (out/'regions.blend').write_bytes(b'controlled blend');(out/'regions.glb').write_bytes(b'controlled glb')
 (out/'regions.json').write_text(json.dumps({'source_sha256':source_sha,
  'geometry_sha256':geometry_sha,
  'palette':[{'name':'white','hex':'#F5F5F2'}],'source_colour_kind':'base',
  'region_registry':{'schema':'3dp/region-registry/1','materials':[{'id':'white','hex':'#f5f5f2'}]},
  'filament_names':['white']}))
elif '--out-stl' in a:
 shutil.copyfile(v('--in'),v('--out-stl'))
 pathlib.Path(v('--report')).write_text(json.dumps({'source_transform':{'scale':1.0,'translation_mm':[0.0,0.0,0.0]}}))
else:
 s=pathlib.Path(v('--source'));o=pathlib.Path(v('--out-dir'));o.mkdir()
 if '--normalize' in a:
  shutil.copyfile(s,o/'normalized.stl');d={'source_transform':{'scale':1.0,'translation_mm':[0.0,0.0,0.0]}}
 else:d={'source_sha256':hashlib.sha256(s.read_bytes()).hexdigest(),'ok':True,'checks':{'bbox_mm':[10,20,100]},'gates':{'manifold':True}}
 (o/'inspection.json').write_text(json.dumps(d))
"#,
    );
    let mesh = root.join("bin/mesh-fixture");
    executable(
        &mesh,
        r#"#!/usr/bin/env python3
import hashlib,json,pathlib,sys
a=sys.argv[1:]
def v(x):return a[a.index(x)+1]
s=pathlib.Path(v('--source'));pathlib.Path(v('--report')).write_text(json.dumps({'source_sha256':hashlib.sha256(s.read_bytes()).hexdigest(),'ok':True,'gates':{'self_intersections':True}}))
"#,
    );
    let source = root.join("source.stl");
    fs::write(&source, b"controlled geometry").unwrap();
    let mut results = Vec::new();
    for (binary, name) in [
        (repo.join("3dp"), "python"),
        (
            Path::new(env!("CARGO_BIN_EXE_threedp-rs")).to_path_buf(),
            "rust",
        ),
    ] {
        let (code, imported) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &[
                "import",
                "--job",
                name,
                "--mesh",
                source.to_str().unwrap(),
                "--height-mm",
                "100",
                "--palette",
                "white:#F5F5F2",
            ],
        );
        assert_eq!(code, 0, "{imported}");
        let (code, first) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &["colours", name, "--base-colour", "white"],
        );
        assert_eq!(code, 0, "{first}");
        assert_eq!(
            first["colours"]["filament_names"],
            serde_json::json!(["white"])
        );
        let (code, second) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &[
                "colours", name, "--assign", "left", "--to", "white", "--box", "0", "0", "0",
                "0.5", "1", "1",
            ],
        );
        assert_eq!(code, 0, "{second}");
        assert_eq!(second["colours"]["edits"].as_array().unwrap().len(), 1);
        let (code, refused) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &[
                "colours", name, "--assign", "left", "--to", "missing", "--box", "0", "0", "0",
                "0.5", "1", "1",
            ],
        );
        assert_eq!(code, 2, "{refused}");
        assert_eq!(refused["error"]["code"], "invalid_assignment");
        let operations = root.join(format!("{name}-ops.json"));
        fs::write(&operations,br#"{"schema":"3dp/region-operations/1","operations":[{"op":"recolour","name":"left","to":"white"}]}"#).unwrap();
        let (code, edited) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &[
                "regions",
                name,
                "--operations",
                operations.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{edited}");
        assert_eq!(edited["colours"]["classification_ran"], false);
        assert_eq!(
            edited["colours"]["region_operations"]["sha256"],
            threedp_rs::evidence::digest(&root.join(format!(
                "{name}/attempts/{}/region-operations.json",
                edited["attempt"].as_str().unwrap()
            )))
            .unwrap()
        );
        results.push((first, second, edited));
    }
    assert_eq!(
        results[0].0["colours"]["source_map"]["sha256"],
        results[1].0["colours"]["source_map"]["sha256"]
    );
    assert_eq!(
        results[0].1["colours"]["edits"],
        results[1].1["colours"]["edits"]
    );
    assert_eq!(
        results[0].2["colours"]["palette_spec"],
        results[1].2["colours"]["palette_spec"]
    );
    fs::remove_dir_all(root).unwrap();
}
