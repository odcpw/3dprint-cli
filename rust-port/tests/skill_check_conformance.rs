use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(binary)
        .args(args)
        .arg("--json")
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
fn skill_checker_wraps_the_same_author_time_findings() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    for args in [
        vec!["skill", "check", "plugin/skills/print-qa", "--strict"],
        vec!["skill", "check", "--all", "--strict"],
    ] {
        let (pc, mut p) = run(&python, &args);
        let (rc, mut r) = run(rust, &args);
        p.as_object_mut().unwrap().remove("meta");
        r.as_object_mut().unwrap().remove("meta");
        assert_eq!(pc, rc);
        assert_eq!(p["skills"], r["skills"]);
        assert_eq!(p["counts"], r["counts"]);
    }
    let (pc, p) = run(&python, &["skill", "check", "missing-skill"]);
    let (rc, r) = run(rust, &["skill", "check", "missing-skill"]);
    assert_eq!((pc, rc), (2, 2));
    assert_eq!(p["error"]["code"], r["error"]["code"]);
}
