use serde_json::{Map, Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use threedp_rs::{evidence, package};

fn add_asset(root: &Path, name: &str, bytes: &[u8], entries: &mut Map<String, Value>) -> Value {
    let local = root.join("assets").join(name);
    fs::write(local, bytes).unwrap();
    let source = json!({
        "path":root.parent().unwrap().join("unmounted-source").join(name),
        "sha256":evidence::digest_bytes(bytes)
    });
    entries.insert(
        package::key(&source),
        json!({
            "source":source,"relative_path":format!("assets/{name}"),
            "sha256":source["sha256"],"bytes":bytes.len()
        }),
    );
    source
}

fn fixture() -> (PathBuf, Value) {
    let root = std::env::temp_dir().join(format!("3dp-rs-package-{}", std::process::id()));
    fs::create_dir_all(root.join("package/assets")).unwrap();
    let package_root = root.join("package");
    let mut entries = Map::new();
    let recipe = add_asset(&package_root, "recipe.json", b"{}", &mut entries);
    let mesh = add_asset(&package_root, "mesh.stl", b"test mesh bytes", &mut entries);
    let gcode = add_asset(&package_root, "plate.gcode", b"G1 X1 E.1\n", &mut entries);
    let project = add_asset(
        &package_root,
        "plate.3mf",
        b"offline project fixture",
        &mut entries,
    );
    let toolpaths = json!({
        "schema":"3dp/toolpaths/1","spatially_verified":true,
        "gcode":gcode,"project":{"artifact":project}
    });
    let paths = add_asset(
        &package_root,
        "toolpaths.json",
        &serde_json::to_vec(&toolpaths).unwrap(),
        &mut entries,
    );
    let decision = |scope: &str| {
        json!({
            "schema":"3dp/review-decision/1","verdict":"accepted","scope":scope,
            "dependencies":{"inputs":{"recipe":recipe,"geometry":mesh}}
        })
    };
    let shape = add_asset(
        &package_root,
        "shape.json",
        &serde_json::to_vec(&decision("shape")).unwrap(),
        &mut entries,
    );
    let manufacturing = add_asset(
        &package_root,
        "manufacturing.json",
        &serde_json::to_vec(&decision("manufacturing")).unwrap(),
        &mut entries,
    );
    let manifest = json!({
        "schema":"3dp/package/1","complete":true,"scope":"Offline white package; physical print unverified.",
        "physically_verified":false,
        "contents":{
            "recipe":recipe,"candidate":{"mesh":mesh},
            "slice":{"filaments":["white"],"toolpaths":paths,"gcode":gcode,"project":project,"geometry":mesh},
            "decisions":{"shape":{"state":"accepted","decision":shape},"manufacturing":{"state":"accepted","decision":manufacturing}}
        },
        "artifacts":entries
    });
    fs::write(
        package_root.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    (package_root, manifest)
}

#[test]
fn relocated_package_keeps_index_and_never_needs_origin() {
    let (root, mut manifest) = fixture();
    let actual = package::validate(&root).unwrap();
    assert_eq!(
        actual,
        json!({
            "schema":"3dp/1","command":"package-validate","ok":true,
            "package":root,"artifacts":7,"physically_verified":false,
            "scope":"Offline white package; physical print unverified."
        })
    );
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .arg("package-validate")
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let body: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(body["schema"], "3dp/1");
    assert_eq!(body["package"], json!(root));
    assert_eq!(body["artifacts"], 7);
    assert_eq!(body["physically_verified"], false);
    manifest["physically_verified"] = json!(true);
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let error = package::validate(&root).unwrap_err();
    assert_eq!(error.code, "package_verification");
    assert_eq!(
        error.message,
        "Manifest physical claim disagrees with the packaged decision."
    );
    assert_eq!(error.exit_code, 2);
    let id = manifest["artifacts"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, item)| item["relative_path"] == "assets/mesh.stl")
        .unwrap()
        .0
        .clone();
    manifest["physically_verified"] = json!(false);
    manifest["artifacts"][&id]["relative_path"] = json!("../escape.stl");
    fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let error = package::validate(&root).unwrap_err();
    assert_eq!(error.code, "package_path");
    assert_eq!(error.message, "Unsafe package-relative path.");
    assert_eq!(error.exit_code, 2);
    fs::remove_dir_all(root.parent().unwrap()).unwrap();
}
