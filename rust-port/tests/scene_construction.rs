use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Command;

fn command(binary: &Path, args: &[&str]) -> (i32, Value) {
    let result = Command::new(binary)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let body: Value = serde_json::from_slice(&result.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&result.stderr)));
    (result.status.code().unwrap(), body)
}

#[test]
fn real_blender_construction_keeps_source_and_checks_reopened_materials() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let Ok(Some(blender)) = threedp_rs::machine::MachineContext::from_process(repo)
        .resolve("engines", "blender", None, false)
    else {
        return;
    };
    let root = std::env::temp_dir().join(format!("3dp-construction-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let source = root.join("source.blend");
    let fixture = repo.join("tests/fixtures/construct_scene_fixture.py");
    let argv = vec![
        blender.display().to_string(),
        "--factory-startup".into(),
        "-b".into(),
        "-t".into(),
        "2".into(),
        "--python-exit-code".into(),
        "1".into(),
        "--python".into(),
        fixture.display().to_string(),
        "--".into(),
        source.display().to_string(),
    ];
    let execution = threedp_rs::engine::run_engine(&argv, &root, "fixture", 45, 1.0).unwrap();
    threedp_rs::engine::require_engine(&execution, &[0]).unwrap();
    let source_hash = threedp_rs::evidence::digest(&source).unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let job = root.join("job");
    let (code, initial) = command(
        binary,
        &[
            "scene",
            "init",
            "--source",
            source.to_str().unwrap(),
            "--job",
            job.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{initial}");
    let recipe = root.join("recipe.json");
    let mut request = json!({"schema":"3dp/scene-construction/1","objects":["socket body","raised key","curved flourish"],
        "label":"fixture","source_material_map":{"porcelain white":"white","cobalt blue":"blue"},
        "material_order":["white","blue"],"materials":{"white":{"hex":"#E0DED0","filament":"white_pla"},
        "blue":{"hex":"#1730B0","filament":"blue_pla"}},"required_materials":["white","blue"],
        "protected_objects":[],"budgets":{"contact_tolerance_mm":0.02,"max_contact_pairs":100,
        "max_output_faces":100000,"samples_per_object":1000,"max_surface_deviation_mm":5,
        "max_protected_deviation_mm":0.02,"max_bounds_error_mm":0.02,"timeout_s":120}});
    fs::write(&recipe, serde_json::to_vec(&request).unwrap()).unwrap();
    let (code, result) = command(
        binary,
        &[
            "scene",
            "construct",
            job.to_str().unwrap(),
            "--recipe",
            recipe.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{result}");
    assert_eq!(result["report"]["geometry_gate_passed"], true);
    assert!(
        result["material_check"]["display_material_triangles"]["blue"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(
        result["material_check"]["triangles"],
        result["monochrome_material_check"]["triangles"]
    );
    assert_eq!(threedp_rs::evidence::digest(&source).unwrap(), source_hash);
    let (code, status) = command(binary, &["scene", "status", job.to_str().unwrap()]);
    assert_eq!(code, 0, "{status}");
    assert_eq!(status["revision"], 0);
    request["union_batch_faces"] = json!(0);
    fs::write(&recipe, serde_json::to_vec(&request).unwrap()).unwrap();
    let (code, refusal) = command(
        binary,
        &[
            "scene",
            "construct",
            job.to_str().unwrap(),
            "--recipe",
            recipe.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 2, "{refusal}");
    assert_eq!(refusal["error"]["code"], "invalid_request");
    let template = root.join("template.3mf");
    let file = fs::File::create(&template).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("3D/3dmodel.model", options).unwrap();
    zip.write_all(b"<model><metadata name=\"Application\">QIDIStudio-test</metadata><resources><object id=\"1\"><components><component objectid=\"2\"/></components></object></resources></model>").unwrap();
    zip.start_file("Metadata/project_settings.config", options)
        .unwrap();
    zip.write_all(
        br##"{"printer_settings_id":"Q2 0.4 nozzle","filament_colour":["#ffffff","#0000ff"]}"##,
    )
    .unwrap();
    zip.finish().unwrap();
    request.as_object_mut().unwrap().remove("union_batch_faces");
    request["objects"] = json!(["socket body", "raised key"]);
    request["material_volume_policy"] = json!({"priority":["blue","white"],
        "max_volume_error_mm3":0.05,"max_overlap_volume_mm3":0.01,"min_material_volume_mm3":0.01,
        "bed_translation_mm":[135,135,0],"build_volume_mm":[270,270,256],
        "project_template_3mf":template,"project_template_sha256":threedp_rs::evidence::digest(&template).unwrap(),
        "filament_order":["white_pla","blue_pla"]});
    fs::write(&recipe, serde_json::to_vec(&request).unwrap()).unwrap();
    let volume_job = root.join("volume-job");
    let (code, initial) = command(
        binary,
        &[
            "scene",
            "init",
            "--source",
            source.to_str().unwrap(),
            "--job",
            volume_job.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{initial}");
    let (code, volume) = command(
        binary,
        &[
            "scene",
            "construct",
            volume_job.to_str().unwrap(),
            "--recipe",
            recipe.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{volume}");
    assert_eq!(volume["report"]["geometry_gate_passed"], true);
    let project = Path::new(volume["volume_project"]["path"].as_str().unwrap());
    let preflight = threedp_rs::qidi_kernel::preflight_multipart(project, false)
        .unwrap()
        .unwrap();
    assert_eq!(preflight["multipart"], true);
    assert_eq!(
        volume["report"]["material_volumes"]["parts"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let gcode = root.join("two-colour.gcode");
    fs::write(&gcode,"G90\nM83\nT0\nG1 X-9 Y0 Z0.2\n; FEATURE: Outer wall\nG1 X-7 Y0 E0.1\nT1\nG1 X-1 Y0 Z4.5\n; FEATURE: Outer wall\nG1 X1 Y0 E0.1\n").unwrap();
    let mapping = root.join("tools.json");
    fs::write(&mapping, br#"{"white_pla":0,"blue_pla":1}"#).unwrap();
    let zones = root.join("zones.json");
    fs::write(
        &zones,
        serde_json::to_vec(&json!([
            {"name":"white body","box_mm":[[-10,-1,0],[-6,1,1]],"tool":0,"min_samples":1},
            {"name":"blue key","box_mm":[[-2,-1,4],[2,1,5]],"tool":1,"min_samples":1}
        ]))
        .unwrap(),
    )
    .unwrap();
    let (code, handoff) = command(
        binary,
        &[
            "material-handoff",
            "--manifest",
            volume["volume_manifest"]["path"].as_str().unwrap(),
            "--project-report",
            volume["volume_project_report"]["path"].as_str().unwrap(),
            "--gcode",
            gcode.to_str().unwrap(),
            "--spool-tools",
            mapping.to_str().unwrap(),
            "--zones",
            zones.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{handoff}");
    assert_eq!(handoff["document"]["spatially_verified"], true);
    fs::write(&mapping, br#"{"white_pla":1,"blue_pla":0}"#).unwrap();
    let (code, refusal) = command(
        binary,
        &[
            "material-handoff",
            "--manifest",
            volume["volume_manifest"]["path"].as_str().unwrap(),
            "--project-report",
            volume["volume_project_report"]["path"].as_str().unwrap(),
            "--gcode",
            gcode.to_str().unwrap(),
            "--spool-tools",
            mapping.to_str().unwrap(),
            "--zones",
            zones.to_str().unwrap(),
        ],
    );
    assert_ne!(code, 0, "{refusal}");
    assert_eq!(refusal["error"]["code"], "material_handoff");
    let tiny_job = root.join("tiny-job");
    let (code, initial) = command(
        binary,
        &[
            "scene",
            "init",
            "--source",
            source.to_str().unwrap(),
            "--job",
            tiny_job.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{initial}");
    request
        .as_object_mut()
        .unwrap()
        .remove("material_volume_policy");
    request["budgets"]["max_output_faces"] = json!(1);
    fs::write(&recipe, serde_json::to_vec(&request).unwrap()).unwrap();
    let (code, failure) = command(
        binary,
        &[
            "scene",
            "construct",
            tiny_job.to_str().unwrap(),
            "--recipe",
            recipe.to_str().unwrap(),
        ],
    );
    assert_ne!(code, 0, "{failure}");
    let record: Value = serde_json::from_slice(
        &fs::read(tiny_job.join("attempts/0002-construct/record.json")).unwrap(),
    )
    .unwrap();
    assert!(
        record["contact_report"]["sha256"].is_string(),
        "contact diagnosis must survive a failed union: {record}"
    );
    let mixed = root.join("mixed.blend");
    let mut mixed_argv = argv.clone();
    mixed_argv.pop();
    mixed_argv.push(mixed.display().to_string());
    mixed_argv.push("--mixed-open".into());
    let execution =
        threedp_rs::engine::run_engine(&mixed_argv, &root, "mixed-fixture", 45, 1.0).unwrap();
    threedp_rs::engine::require_engine(&execution, &[0]).unwrap();
    let mixed_job = root.join("mixed-job");
    let (code, initial) = command(
        binary,
        &[
            "scene",
            "init",
            "--source",
            mixed.to_str().unwrap(),
            "--job",
            mixed_job.to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0, "{initial}");
    request["budgets"]["max_output_faces"] = json!(100000);
    request["material_volume_policy"] = json!({"priority":["blue","white"],
        "max_volume_error_mm3":0.05,"max_overlap_volume_mm3":0.01,
        "min_material_volume_mm3":0.01,"bed_translation_mm":[135,135,0],
        "build_volume_mm":[270,270,256]});
    fs::write(&recipe, serde_json::to_vec(&request).unwrap()).unwrap();
    let (code, failure) = command(
        binary,
        &[
            "scene",
            "construct",
            mixed_job.to_str().unwrap(),
            "--recipe",
            recipe.to_str().unwrap(),
        ],
    );
    assert_ne!(code, 0, "{failure}");
    let record: Value = serde_json::from_slice(
        &fs::read(mixed_job.join("attempts/0002-construct/record.json")).unwrap(),
    )
    .unwrap();
    assert!(
        record["material_source_audit"]["sha256"].is_string(),
        "source audit must survive a failed construction: {record}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn blender_local_cleanup_and_mixed_material_source_guards() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let Ok(Some(blender)) = threedp_rs::machine::MachineContext::from_process(repo)
        .resolve("engines", "blender", None, false)
    else {
        return;
    };
    let root =
        std::env::temp_dir().join(format!("3dp-construction-guards-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    for (fixture, witness) in [
        ("opposed_pair_cleanup_fixture.py", "\"bad_rejected\": true"),
        (
            "material_source_split_fixture.py",
            "\"open_patch_rejected\": true",
        ),
    ] {
        let argv = vec![
            blender.display().to_string(),
            "--factory-startup".into(),
            "-b".into(),
            "-t".into(),
            "2".into(),
            "--python-exit-code".into(),
            "1".into(),
            "--python".into(),
            repo.join("tests/fixtures")
                .join(fixture)
                .display()
                .to_string(),
        ];
        let run = threedp_rs::engine::run_engine(&argv, &root, fixture, 45, 1.0).unwrap();
        threedp_rs::engine::require_engine(&run, &[0]).unwrap();
        let log = fs::read_to_string(run["log"].as_str().unwrap()).unwrap();
        assert!(log.contains(witness), "{fixture}: {log}");
    }
    fs::remove_dir_all(root).unwrap();
}
