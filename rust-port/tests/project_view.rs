use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use threedp_rs::{evidence, project_view};

fn print_mesh(path: &Path) {
    let header = json!({"schema":"3dp/print-mesh/1","vertices":3,"triangles":1,
        "attributes":[{"name":"colour","size":3},{"name":"part","size":1},{"name":"risk","size":3}]}).to_string();
    let mut bytes = b"3DPMESH1".to_vec();
    bytes.extend((header.len() as u32).to_le_bytes());
    bytes.extend(header.as_bytes());
    for value in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        bytes.extend(value.to_le_bytes());
    }
    for value in [0_i32, 1, 2] {
        bytes.extend(value.to_le_bytes());
    }
    for value in [0.8_f32, 0.2, 0.1, 0.8, 0.2, 0.1, 0.8, 0.2, 0.1] {
        bytes.extend(value.to_le_bytes());
    }
    for value in [0.0_f32, 0.0, 0.0] {
        bytes.extend(value.to_le_bytes());
    }
    for value in [0.1_f32, 0.2, 0.9, 0.1, 0.2, 0.9, 0.1, 0.2, 0.9] {
        bytes.extend(value.to_le_bytes());
    }
    fs::write(path, bytes).unwrap();
}

#[test]
fn project_page_reuses_assets_and_marks_old_simulation_after_design_edit() {
    let root = std::env::temp_dir().join(format!("3dp-project-page-{}", uuid::Uuid::new_v4()));
    let refs = root.join("refs");
    let sim = root.join("sim");
    fs::create_dir_all(&refs).unwrap();
    fs::create_dir_all(&sim).unwrap();
    fs::write(refs.join("front.png"), b"concept image").unwrap();
    let design = root.join("design.stl");
    fs::write(&design, b"solid a\nendsolid a\n").unwrap();
    let design_sha = evidence::digest(&design).unwrap();
    let mesh = sim.join("print.mesh");
    print_mesh(&mesh);
    let mesh_sha = evidence::digest(&mesh).unwrap();
    fs::write(
        sim.join("simulation.json"),
        json!({"schema":"3dp/simulation/1",
        "meshes":{"kept":{"sha256":mesh_sha}},"gcode":{"sha256":"gcode-a"},
        "slice_source":{"status":"verified","model":{"sha256":design_sha}},
        "model":{"name":"test","calibrated":false},"summary":{"verdict":"ok"}})
        .to_string(),
    )
    .unwrap();
    let mut options = project_view::Options {
        project: root.clone(),
        design: Some(design.clone()),
        simulation: Some(sim.clone()),
        ..Default::default()
    };
    let first = project_view::build(&options).unwrap();
    assert_eq!(first["assets_copied"], 3);
    assert_eq!(first["assets_reused"], 0);
    assert_eq!(first["simulation_stale_for_design"], false);
    assert_eq!(first["design_source_status"], "exact_source");
    assert_eq!(project_view::build(&options).unwrap_err().exit_code, 5);

    options.design = None;
    options.simulation = None;
    options.force = true;
    let second = project_view::build(&options).unwrap();
    assert_eq!(second["assets_copied"], 0);
    assert_eq!(second["assets_reused"], 3);

    fs::write(&design, b"solid revised\nendsolid revised\n").unwrap();
    let changed = project_view::build(&options).unwrap();
    assert_eq!(changed["assets_copied"], 1);
    assert_eq!(changed["assets_reused"], 2);
    assert_eq!(changed["simulation_stale_for_design"], true);
    assert_eq!(changed["design_source_status"], "different_asset");
    assert_eq!(
        project_view::build(&options).unwrap()["simulation_stale_for_design"],
        true
    );
    let page = fs::read_to_string(root.join("review/index.html")).unwrap();
    assert!(page.contains("\"stale_for_design\":true"));
    let sources: Value =
        serde_json::from_slice(&fs::read(root.join("review/sources.json")).unwrap()).unwrap();
    assert_eq!(sources["design"], design.to_string_lossy().as_ref());
    for state in ["kept", "removed"] {
        let directory = sim.join("photo").join(state);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("iso-printed.png"), state.as_bytes()).unwrap();
    }
    let paired = project_view::build(&options).unwrap();
    assert_eq!(paired["assets_copied"], 2);
    let sources: Value =
        serde_json::from_slice(&fs::read(root.join("review/sources.json")).unwrap()).unwrap();
    assert_eq!(sources["renders"].as_array().unwrap().len(), 2);
    fs::remove_dir_all(root).unwrap();
}
