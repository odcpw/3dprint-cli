#[cfg(target_os = "linux")]
mod live_blender {
    use serde_json::{Value, json};
    use std::fs;
    use std::path::Path;
    use threedp_rs::{engine, evidence, machine, package, package_build};

    fn file(root: &Path, name: &str, data: &[u8]) -> Value {
        let path = root.join(name);
        fs::write(&path, data).unwrap();
        serde_json::to_value(evidence::artifact(&path).unwrap()).unwrap()
    }
    fn document(root: &Path, name: &str, data: &Value) -> Value {
        file(root, name, &serde_json::to_vec(data).unwrap())
    }
    #[test]
    fn real_blender_editable_package_relocates_and_detects_tampering() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let machine = machine::MachineContext::from_process(repo);
        let Ok(Some(blender)) = machine.resolve("engines", "blender", None, false) else {
            return;
        };
        let root = std::env::temp_dir().join(format!("3dp-rs-package-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let script = root.join("create.py");
        fs::write(&script,b"import bpy,sys\nbpy.ops.mesh.primitive_cube_add(size=10)\nbpy.context.object.name='Part'\nbpy.ops.wm.save_as_mainfile(filepath=sys.argv[sys.argv.index('--')+1],compress=True)\n").unwrap();
        let blend = root.join("colours.blend");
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
            blend.display().to_string(),
        ];
        let result = engine::run_engine(&argv, &root, "create", 45, 1.0).unwrap();
        engine::require_engine(&result, &[0]).unwrap();
        let blend_ref = serde_json::to_value(evidence::artifact(&blend).unwrap()).unwrap();
        let asset = file(&root, "asset.json", b"{}\n");
        let image = file(&root, "front.png", b"image\n");
        let mesh = file(&root, "mesh.stl", b"mesh\n");
        let generation = document(
            &root,
            "generation.json",
            &json!({"schema":"3dp/generation/1","outputs":[mesh]}),
        );
        let intent = json!({"schema":"3dp/recipe/1","name":"example","references":[{"name":"front","direction":"-Y","image":image}],"size":{"height_mm":100,"tolerance_mm":0.5},"construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},"materials":[{"name":"pink","display_rgb":"#FFC0CB"},{"name":"purple","display_rgb":"#833BCC"},{"name":"white","display_rgb":"#FFFFFF"},{"name":"black","display_rgb":"#000000"},{"name":"glow","display_rgb":"#DAFF80"}],"regions":[{"name":"front_band","material":"pink","intent":"Front surface; select after reconstruction"}],"protected_features":[{"name":"outline","kind":"geometry","intent":"Preserve the supplied silhouette"}],"bed":{"floor_cut_mm":0},"repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.25,"closing_steps":0,"remesh_mm":null,"rescale_input":false},"text":[],"process":{"nozzle_mm":0.4,"printer_profile":asset,"process_profile":asset},"filaments":{"pink":asset,"purple":asset,"white":asset,"black":asset,"glow":asset},"output":{"mode":"white","filament":"white"},"budgets":{"max_iterations":3,"max_generations":1,"timeout_s":1800,"memory_gib":8,"disk_gib":1}});
        let recipe = document(&root, "recipe.json", &intent);
        let project = file(&root, "qidi.3mf", b"project\n");
        let gcode = file(&root, "plate.gcode", b"; G-code\n");
        let toolpaths = document(
            &root,
            "toolpaths.json",
            &json!({"schema":"3dp/toolpaths/1","spatially_verified":true,"gcode":gcode,"project":{"artifact":project,"matches_analyzed_gcode":true}}),
        );
        let candidate = json!({"id":"0001-import","mesh":mesh,"checks_passed":true});
        let colours = json!({"blend":blend_ref,"glb":mesh,"report":asset});
        let sliced = json!({"recipe":recipe,"filaments":["white"],"nozzle_mm":0.4,"print_time_s":10,"filament_g":1,"warnings":"","project":project,"gcode":gcode,"toolpaths":toolpaths,"geometry":mesh});
        let mut states = json!({"shape":{"state":"accepted"},"manufacturing":{"state":"accepted"},"materials":{"state":"unchecked"}});
        for scope in ["shape", "manufacturing"] {
            let decision = document(
                &root,
                &format!("{scope}.json"),
                &json!({"schema":"3dp/scoped-review/1","scope":scope,"verdict":"accepted","physically_verified":false,"dependencies":{"inputs":{"recipe":recipe,"geometry":mesh,"render":{"images":{"front":image}}}}}),
            );
            states[scope]["decision"] = decision;
        }
        let spec = json!({"generation":generation,"references":{"front":image}});
        let output = root.join("package");
        let directory = root.join("attempt");
        fs::create_dir(&directory).unwrap();
        let result = package_build::build(&package_build::BuildOptions {
            root: &root,
            spec: &spec,
            candidate: &candidate,
            colours: Some(&colours),
            sliced: Some(&sliced),
            states: &states,
            output: &output,
            directory: &directory,
            permissions: None,
        })
        .unwrap();
        assert_eq!(result["validation"]["physically_verified"], false);
        assert_eq!(result["validation"]["schema"], "3dp/1");
        assert_eq!(result["validation"]["command"], "package-validate");
        assert_eq!(result["validation"]["ok"], true);
        assert!(result["validation"]["artifacts"].as_u64().unwrap() >= 12);
        assert_eq!(
            package::validate(&output).unwrap()["artifacts"],
            result["validation"]["artifacts"]
        );
        let relocated = root.join("moved");
        fs::rename(&output, &relocated).unwrap();
        assert_eq!(package::validate(&relocated).unwrap()["ok"], true);
        let indexed: Value =
            serde_json::from_slice(&fs::read(relocated.join("manifest.json")).unwrap()).unwrap();
        let relative = indexed["artifacts"][package::key(&gcode)]["relative_path"]
            .as_str()
            .unwrap();
        fs::write(relocated.join(relative), b"tampered").unwrap();
        assert_eq!(
            package::validate(&relocated).unwrap_err().code,
            "artifact_changed"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
