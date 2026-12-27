use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn viewer_build_matches_python_html_and_rejects_changed_meshes() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let temp = std::env::temp_dir().join(format!("3dp-rs-viewer-{}", std::process::id()));
    fs::create_dir_all(temp.join("py")).unwrap();
    fs::create_dir_all(temp.join("rs")).unwrap();
    let mesh = temp.join("mesh.stl");
    fs::write(&mesh, b"fixture STL bytes").unwrap();
    let spec = temp.join("spec.json");
    let mut document = json!({
        "schema":"3dp/viewer/1","title":"<script>Grüezi & friends</script>",
        "models":[{"name":"</script>","note":"unreviewed 🖨️","units":"mm","mesh":threedp_rs::evidence::artifact(&mesh).unwrap()}]
    });
    fs::write(&spec, serde_json::to_vec(&document).unwrap()).unwrap();
    let py_page = temp.join("py/review.html");
    let rs_page = temp.join("rs/review.html");
    let call = |binary: &Path, output: &Path| {
        let process = Command::new(binary)
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .args(["viewer", "--spec"])
            .arg(&spec)
            .arg("--output")
            .arg(output)
            .output()
            .unwrap();
        assert!(
            process.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&process.stderr)
        );
        (
            process.status.code().unwrap(),
            serde_json::from_slice::<Value>(&process.stdout).unwrap(),
        )
    };
    let (py_code, py) = call(&repo.join("3dp"), &py_page);
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &rs_page);
    assert_eq!((py_code, rs_code), (0, 0));
    assert_eq!(fs::read(&py_page).unwrap(), fs::read(&rs_page).unwrap());
    assert_eq!(
        fs::read(temp.join("py/review-assets/0.stl")).unwrap(),
        fs::read(temp.join("rs/review-assets/0.stl")).unwrap()
    );
    assert_eq!(rs["page"]["sha256"], py["page"]["sha256"]);
    assert_eq!(rs["models"], py["models"]);
    let (py_code, py) = call(&repo.join("3dp"), &py_page);
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &rs_page);
    assert_eq!((py_code, rs_code), (2, 2));
    assert_eq!(rs["error"]["code"], py["error"]["code"]);
    fs::write(&mesh, b"changed mesh bytes").unwrap();
    let shared_output = temp.join("other.html");
    let (py_code, py) = call(&repo.join("3dp"), &shared_output);
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &shared_output);
    assert_eq!((py_code, rs_code), (5, 5));
    assert_eq!(rs["error"], py["error"]);
    assert!(!shared_output.exists());
    let glb = temp.join("external.glb");
    let body = br#"{"buffers":[{"uri":"https://example.invalid/data.bin"}],"images":[]}"#;
    let mut bytes = Vec::new();
    for part in [
        0x46546c67_u32,
        2,
        (20 + body.len()) as u32,
        body.len() as u32,
        0x4e4f534a,
    ] {
        bytes.extend(part.to_le_bytes());
    }
    bytes.extend(body);
    fs::write(&glb, bytes).unwrap();
    document["models"][0]["mesh"] = json!(threedp_rs::evidence::artifact(&glb).unwrap());
    fs::write(&spec, serde_json::to_vec(&document).unwrap()).unwrap();
    let (py_code, py) = call(&repo.join("3dp"), &shared_output);
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &shared_output);
    assert_eq!((py_code, rs_code), (2, 2));
    assert_eq!(rs["error"], py["error"]);
    document["models"][0]["mesh"] = json!(threedp_rs::evidence::artifact(&mesh).unwrap());
    document["models"][0]["units"] = json!("cm");
    fs::write(&spec, serde_json::to_vec(&document).unwrap()).unwrap();
    let (py_code, py) = call(&repo.join("3dp"), &shared_output);
    let (rs_code, rs) = call(Path::new(env!("CARGO_BIN_EXE_threedp-rs")), &shared_output);
    assert_eq!((py_code, rs_code), (2, 2));
    assert_eq!(rs["error"], py["error"]);
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn relocated_binary_uses_runtime_repository_root() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let temp = std::env::temp_dir().join(format!("3dp-rs-relocated-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&temp).unwrap();
    let binary = temp.join("threedp-rs");
    fs::copy(env!("CARGO_BIN_EXE_threedp-rs"), &binary).unwrap();
    let mesh = temp.join("mesh.stl");
    fs::write(&mesh, b"mesh fixture").unwrap();
    let spec = temp.join("spec.json");
    fs::write(&spec, serde_json::to_vec(&json!({
        "schema":"3dp/viewer/1","title":"Relocated",
        "models":[{"name":"mesh","note":"fixture","units":"mm","mesh":threedp_rs::evidence::artifact(&mesh).unwrap()}]
    })).unwrap()).unwrap();
    let output = temp.join("result.html");
    let run = |root: Option<&Path>| {
        let mut command = Command::new(&binary);
        command
            .current_dir(&temp)
            .env_remove("THREEDP_ROOT")
            .args(["viewer", "--spec"])
            .arg(&spec)
            .arg("--output")
            .arg(&output);
        if let Some(root) = root {
            command.env("THREEDP_ROOT", root);
        }
        let result = command.output().unwrap();
        (
            result.status.code(),
            serde_json::from_slice::<Value>(&result.stdout).unwrap(),
        )
    };
    let (code, refusal) = run(None);
    assert_eq!(code, Some(3));
    assert_eq!(refusal["error"]["code"], "environment_unavailable");
    let (code, success) = run(Some(repo));
    assert_eq!(code, Some(0));
    assert_eq!(success["ok"], true);
    assert!(output.is_file());
    fs::remove_dir_all(temp).unwrap();
}
