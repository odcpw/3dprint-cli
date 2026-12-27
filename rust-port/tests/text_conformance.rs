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
fn run(binary: &Path, root: &Path, blender: &Path, mesh: &Path, args: &[&str]) -> (i32, Value) {
    let mut paths = vec![root.join("bin")];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let output = Command::new(binary)
        .current_dir(root)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("THREEDP_ENGINE_BLENDER", blender)
        .env("THREEDP_INTERPRETER_MESH", mesh)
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
fn text_relief_runs_bounded_font_and_blender_engines() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-text-{}", uuid::Uuid::new_v4()));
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
if any('text_relief.py' in x for x in sys.argv):
 s=pathlib.Path(v('--source'));o=pathlib.Path(v('--output'));o.mkdir()
 shutil.copyfile(s,o/'prepared.stl');(o/'text.json').write_text('{}');(o/'editable.blend').write_bytes(b'editable')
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
if '-m' in a:
 pathlib.Path(v('--output')).write_text(json.dumps({'schema':'3dp/font-coverage/1','content':'Ada','glyphs':{'U+0041':'A'}}))
else:
 s=pathlib.Path(v('--source'))
 pathlib.Path(v('--report')).write_text(json.dumps({'source_sha256':hashlib.sha256(s.read_bytes()).hexdigest(),'ok':True,'gates':{'self_intersections':True}}))
"#,
    );
    let source = root.join("source.stl");
    fs::write(&source, b"controlled geometry").unwrap();
    let font = root.join("font.ttf");
    fs::write(&font, b"controlled font").unwrap();
    let license = root.join("license.txt");
    fs::write(&license, b"permitted").unwrap();
    let selection = root.join("selection.json");
    fs::write(&selection, b"{}").unwrap();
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
        let request = root.join(format!("{name}-request.json"));
        let item =
            |path: &Path| json!({"path":path,"sha256":threedp_rs::evidence::digest(path).unwrap()});
        let mut doc = json!({"schema":"3dp/text-relief/1","content":"Ada","geometry_sha256":imported["candidate"]["mesh"]["sha256"],
            "selection":item(&selection),"font":item(&font),"font_license":item(&license),
            "size_mm":10.0,"stroke_offset_mm":0.3,"relief_mm":1.5,"overlap_mm":0.8,"text_voxel_mm":0.08,
            "frame":[[1,0,0,0],[0,1,0,0],[0,0,1,0],[0,0,0,1]]});
        fs::write(&request, serde_json::to_vec(&doc).unwrap()).unwrap();
        let (code, relief) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &["text", name, "--request", request.to_str().unwrap()],
        );
        assert_eq!(code, 0, "{relief}");
        assert_eq!(
            relief["candidate"]["mesh"]["sha256"],
            imported["candidate"]["mesh"]["sha256"]
        );
        let record: Value = serde_json::from_slice(
            &fs::read(root.join(format!("{name}/attempts/0002-text/result.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(record["state"], "completed");
        assert_eq!(
            record["candidate"]["text_source"]["editable"]["sha256"],
            item(&root.join(format!("{name}/attempts/0002-text/text/editable.blend")))["sha256"]
        );
        doc["geometry_sha256"] = json!("0".repeat(64));
        let stale = root.join(format!("{name}-stale.json"));
        fs::write(&stale, serde_json::to_vec(&doc).unwrap()).unwrap();
        let (code, refused) = run(
            &binary,
            &root,
            &blender,
            &mesh,
            &["text", name, "--request", stale.to_str().unwrap()],
        );
        assert_eq!(code, 5, "{refused}");
        assert_eq!(refused["error"]["code"], "text_geometry");
        doc["geometry_sha256"] = imported["candidate"]["mesh"]["sha256"].clone();
        for (suffix, field, value, expected) in [
            ("newline", "content", json!("Ada\nEva"), "text_content"),
            ("pitch", "text_voxel_mm", json!(0.5), "text_resolution"),
        ] {
            let mut bad = doc.clone();
            bad[field] = value;
            let path = root.join(format!("{name}-{suffix}.json"));
            fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
            let (code, refused) = run(
                &binary,
                &root,
                &blender,
                &mesh,
                &["text", name, "--request", path.to_str().unwrap()],
            );
            assert_eq!(code, 2, "{refused}");
            assert_eq!(refused["error"]["code"], expected);
        }
    }
    fs::remove_dir_all(root).unwrap();
}
