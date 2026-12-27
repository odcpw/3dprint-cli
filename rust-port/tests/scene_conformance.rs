use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, args: &[&str]) -> (i32, Value) {
    let out = Command::new(binary)
        .args(args)
        .arg("--json")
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
fn real_blender_scene_revision_and_export_match_python() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let machine = threedp_rs::machine::MachineContext::from_process(repo);
    let Ok(Some(blender)) = machine.resolve("engines", "blender", None, false) else {
        return;
    };
    let root = std::env::temp_dir().join(format!("3dp-rs-scene-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("original.blend");
    let script = root.join("create.py");
    fs::write(&script,b"import bpy,sys\nbpy.context.scene.unit_settings.system='METRIC'\nbpy.context.scene.unit_settings.scale_length=.001\nbpy.ops.mesh.primitive_cube_add(size=10)\nbpy.context.object.name='Bloom'\nbpy.context.object.location=(12,0,5)\nbpy.ops.mesh.primitive_cube_add(size=10)\nbpy.context.object.name='Protected'\nbpy.context.object.location=(-20,0,5)\nbpy.ops.wm.save_as_mainfile(filepath=sys.argv[sys.argv.index('--')+1],compress=True)\n").unwrap();
    let argv = vec![
        blender.display().to_string(),
        "--factory-startup".to_owned(),
        "-b".to_owned(),
        "-t".to_owned(),
        "2".to_owned(),
        "--python-exit-code".to_owned(),
        "1".to_owned(),
        "--python".to_owned(),
        script.display().to_string(),
        "--".to_owned(),
        source.display().to_string(),
    ];
    let execution = threedp_rs::engine::run_engine(&argv, &root, "fixture", 45, 1.0).unwrap();
    threedp_rs::engine::require_engine(&execution, &[0]).unwrap();
    let request = root.join("edit.json");
    fs::write(&request,serde_json::to_vec(&json!({"schema":"3dp/scene-edit/1","feature":"bloom","operations":[{"kind":"translate","mm":[1,2,0]}],"protect":["Protected"]})).unwrap()).unwrap();
    let views = root.join("views.json");
    fs::write(&views,serde_json::to_vec(&json!([{"name":"assembled","target_mm":[0,0,10],"direction":[30,-50,60],"scale_mm":80,"resolution":[256,256]}])).unwrap()).unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let mut jobs = Vec::new();
    for (lane, binary) in [("python", python.as_path()), ("rust", rust)] {
        let job = root.join(lane);
        jobs.push(job.clone());
        let job_s = job.to_str().unwrap();
        let source_s = source.to_str().unwrap();
        let request_s = request.to_str().unwrap();
        let views_s = views.to_str().unwrap();
        for args in [
            vec!["scene", "init", "--source", source_s, "--job", job_s],
            vec![
                "scene", "feature", job_s, "--name", "bloom", "--object", "Bloom",
            ],
            vec!["scene", "apply", job_s, "--request", request_s],
            vec!["scene", "render", job_s, "--views", views_s],
            vec![
                "scene", "export", job_s, "--object", "Bloom", "--label", "single",
            ],
            vec!["scene", "gallery", job_s],
        ] {
            let (code, value) = run(binary, &args);
            assert_eq!(code, 0, "{lane}: {args:?}: {value}");
        }
        let (code, status) = run(binary, &["scene", "status", job_s]);
        assert_eq!(code, 0);
        assert_eq!(status["revision"], 1);
        assert_eq!(status["exports"][0]["geometry_gate_passed"], true);
        let bad = root.join("bad.json");
        fs::write(&bad,serde_json::to_vec(&json!({"schema":"3dp/scene-edit/1","feature":"missing","operations":[{"kind":"translate","mm":[1,0,0]}]})).unwrap()).unwrap();
        let (code, refusal) = run(
            binary,
            &["scene", "apply", job_s, "--request", bad.to_str().unwrap()],
        );
        assert_eq!(code, 2);
        assert_eq!(refusal["error"]["code"], "missing_selection");
    }
    let before =
        threedp_rs::evidence::digest(&jobs[0].join("attempts/0003-apply/scene.blend")).unwrap();
    let after =
        threedp_rs::evidence::digest(&jobs[1].join("attempts/0003-apply/scene.blend")).unwrap();
    assert_eq!(before, after);
    let before =
        threedp_rs::evidence::digest(&jobs[0].join("attempts/0005-export/single.stl")).unwrap();
    let after =
        threedp_rs::evidence::digest(&jobs[1].join("attempts/0005-export/single.stl")).unwrap();
    assert_eq!(before, after);
    fs::remove_dir_all(root).unwrap();
}
