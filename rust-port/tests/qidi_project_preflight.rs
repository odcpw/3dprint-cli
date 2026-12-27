use std::fs::File;
use std::io::Write;
use std::path::Path;
use threedp_rs::qidi_kernel::preflight_multipart;

fn archive(path: &Path, multipart: bool, settings: Option<&str>) {
    let file = File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("3D/3dmodel.model", options).unwrap();
    zip.write_all(if multipart {b"<model><resources><object><components><component objectid='2'/></components></object></resources></model>"}
        else {b"<model><resources><object><mesh/></object></resources></model>"}).unwrap();
    if let Some(settings) = settings {
        zip.start_file("Metadata/project_settings.config", options)
            .unwrap();
        zip.write_all(settings.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn multipart_requires_saved_printer_identity_before_engine_start() {
    let root = std::env::temp_dir().join(format!("3dp-qidi-project-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("project.3mf");
    archive(&path, true, None);
    assert_eq!(
        preflight_multipart(&path, false).unwrap_err().code,
        "qidi_project_metadata"
    );
    archive(&path, true, Some(r##"{"filament_colour":["#ffffff"]}"##));
    assert_eq!(
        preflight_multipart(&path, false).unwrap_err().code,
        "qidi_project_metadata"
    );
    archive(
        &path,
        true,
        Some(r#"{"printer_settings_id":"Q2 0.4 nozzle"}"#),
    );
    assert_eq!(
        preflight_multipart(&path, false).unwrap().unwrap()["printer_settings_id"],
        "Q2 0.4 nozzle"
    );
    archive(&path, false, None);
    assert!(preflight_multipart(&path, false).unwrap().is_none());
    assert_eq!(
        preflight_multipart(&path, true).unwrap_err().code,
        "qidi_project_metadata"
    );
    std::fs::remove_dir_all(root).unwrap();
}
