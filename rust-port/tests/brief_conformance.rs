use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(binary: &Path, base: &Path, refs: &[PathBuf], name: &str) -> (i32, Value) {
    let mut cmd = Command::new(binary);
    cmd.args([
        "brief",
        "init",
        "--name",
        name,
        "--intent",
        "A small widget that holds a part.",
        "--base",
    ])
    .arg(base);
    for path in refs {
        cmd.arg("--ref").arg(path);
    }
    let output = cmd.arg("--json").output().unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    (output.status.code().unwrap(), value)
}

fn normalized(value: &Value, base: &Path) -> Value {
    let mut value = value.clone();
    value.as_object_mut().unwrap().remove("meta");
    value["created_utc"] = Value::String("TIMESTAMP".to_owned());
    let raw = serde_json::to_string(&value)
        .unwrap()
        .replace(&base.display().to_string(), "<BASE>");
    serde_json::from_str(&raw).unwrap()
}

#[test]
fn brief_init_matches_python_for_view_file_and_refusal() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-brief-init-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let photo = root.join("Front View.png");
    fs::write(&photo, b"photo-evidence").unwrap();
    let step = root.join("board.step");
    fs::write(&step, b"geometry-evidence").unwrap();
    let py = root.join("python");
    let rs = root.join("rust");
    let refs = vec![photo, step];
    let (pc, p) = run(&python, &py, &refs, "small-widget");
    let (rc, r) = run(rust, &rs, &refs, "small-widget");
    assert_eq!((pc, rc), (0, 0));
    assert_eq!(normalized(&p, &py), normalized(&r, &rs));
    let py_brief = fs::read_to_string(py.join("small-widget/brief/brief.md")).unwrap();
    let rs_brief = fs::read_to_string(rs.join("small-widget/brief/brief.md")).unwrap();
    let date = regex::Regex::new(r"20\d\d-\d\d-\d\dT\d\d:\d\d:\d\dZ").unwrap();
    assert_eq!(
        date.replace(&py_brief, "TIMESTAMP"),
        date.replace(&rs_brief, "TIMESTAMP")
    );
    for binary in [&python as &Path, rust] {
        let path = if binary == python {
            py.join("small-widget/brief/brief.md")
        } else {
            rs.join("small-widget/brief/brief.md")
        };
        let output = Command::new(binary)
            .args(["brief", "validate"])
            .arg(path)
            .args(["--require-artifacts", "--strict", "--json"])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["gates_unmet"], p["gates_unmet"]);
    }
    let (pc, _) = run(&python, &py, &refs, "small-widget");
    let (rc, _) = run(rust, &rs, &refs, "small-widget");
    assert_eq!((pc, rc), (2, 2));
    fs::remove_dir_all(root).unwrap();
}
