use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, path: &Path) -> (i32, Value) {
    let output = Command::new(binary)
        .args(["doc", "validate"])
        .arg(path)
        .arg("--require-artifacts")
        .arg("--strict")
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

fn copy_tree(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for item in fs::read_dir(source).unwrap() {
        let item = item.unwrap();
        let dest = destination.join(item.file_name());
        if item.file_type().unwrap().is_dir() {
            copy_tree(&item.path(), &dest);
        } else if item.file_type().unwrap().is_file() {
            fs::copy(item.path(), dest).unwrap();
        }
    }
}

#[test]
fn markdown_and_toml_use_the_same_cad_contract() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-formats-{}", uuid::Uuid::new_v4()));
    copy_tree(&repo.join("plugin/skills/_shared/examples/docs"), &root);
    let original = fs::read_to_string(root.join("cad-part.json")).unwrap();
    let markdown = root.join("cad-part.md");
    fs::write(
        &markdown,
        format!("# CAD part\n\n```json\n{original}\n```\n"),
    )
    .unwrap();
    let (python_code, python_output) = run(&python, &markdown);
    let (rust_code, rust_output) = run(rust, &markdown);
    assert_eq!(rust_code, python_code, "{rust_output}");
    assert_eq!(rust_output["gates"], python_output["gates"]);
    assert_eq!(
        rust_output["artifacts_unresolved"],
        python_output["artifacts_unresolved"]
    );

    let mut data: Value = serde_json::from_str(&original).unwrap();
    data["checks"].as_object_mut().unwrap().remove("measure");
    let toml = root.join("cad-part.toml");
    fs::write(&toml, toml::to_string(&data).unwrap()).unwrap();
    let (python_code, python_output) = run(&python, &toml);
    let (rust_code, rust_output) = run(rust, &toml);
    assert_eq!(rust_code, python_code, "{rust_output}");
    assert_eq!(rust_output["gates"], python_output["gates"]);
    assert_eq!(
        rust_output["artifacts_unresolved"],
        python_output["artifacts_unresolved"]
    );

    fs::write(&markdown, "# CAD part\n\nNo contract block.\n").unwrap();
    let (python_code, python_output) = run(&python, &markdown);
    let (rust_code, rust_output) = run(rust, &markdown);
    assert_eq!(rust_code, python_code);
    assert_eq!(rust_output["error"]["code"], python_output["error"]["code"]);
    fs::remove_dir_all(root).unwrap();
}
