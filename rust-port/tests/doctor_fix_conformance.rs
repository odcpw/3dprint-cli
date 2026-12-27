use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(binary: &Path, root: &Path, base: &Path, home: &Path, args: &[&str]) -> (i32, Value) {
    let output = Command::new(binary)
        .current_dir(root)
        .env("THREEDP_PROJECT_BASE", base)
        .env("THREEDP_DOCTOR_HOME", home)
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
fn doctor_fix_dry_run_apply_undo_and_refuse_nonempty_directory() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let box_root = std::env::temp_dir().join(format!("3dp-rust-doctor-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&box_root).unwrap();
    let base = box_root.join("print");
    let home = box_root.join(".doctor");
    let (code, dry) = run(
        binary,
        &root,
        &base,
        &home,
        &["doctor", "--fix", "--dry-run", "--only", "project.base"],
    );
    assert_eq!(code, 1);
    assert_eq!(dry["fix"]["planned"].as_array().unwrap().len(), 1);
    assert_eq!(dry["artifacts"]["written"], false);
    assert!(!base.exists());
    assert!(!home.exists());
    let (code, applied) = run(
        binary,
        &root,
        &base,
        &home,
        &["doctor", "--fix", "--only", "project.base"],
    );
    assert_eq!(code, 0, "{applied}");
    assert!(base.is_dir());
    assert_eq!(applied["fix"]["applied"][0]["op"], "mkdir");
    let (_, listed) = run(binary, &root, &base, &home, &["doctor", "ls"]);
    assert_eq!(listed["runs"][0]["actions"], 1);
    let (code, undone) = run(binary, &root, &base, &home, &["doctor", "undo", "latest"]);
    assert_eq!(code, 0, "{undone}");
    assert!(!base.exists());
    let (code, _) = run(
        binary,
        &root,
        &base,
        &home,
        &["doctor", "--fix", "--only", "project.base"],
    );
    assert_eq!(code, 0);
    std::fs::write(base.join("keep.txt"), b"owned by project").unwrap();
    let (code, refusal) = run(binary, &root, &base, &home, &["doctor", "undo", "latest"]);
    assert_eq!(code, 2);
    assert_eq!(refusal["undo"]["outcomes"][0]["status"], "refused");
    assert!(base.join("keep.txt").is_file());
    std::fs::remove_dir_all(&box_root).unwrap();
}

#[test]
fn vendor_registration_is_planned_but_requires_yes() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .canonicalize()
        .unwrap();
    let binary = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let box_root = std::env::temp_dir().join(format!("3dp-rust-vendor-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&box_root).unwrap();
    let home = box_root.join(".doctor");
    let run = |args: &[&str]| {
        let output = Command::new(binary)
            .current_dir(&root)
            .env("HOME", &box_root)
            .env("THREEDP_DOCTOR_HOME", &home)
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
            serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        )
    };
    let (code, dry) = run(&[
        "doctor",
        "--fix",
        "--dry-run",
        "--only",
        "plugin.claude.marketplace",
    ]);
    assert_eq!(code, 1, "{dry}");
    assert_eq!(dry["fix"]["planned"][0]["op"], "vendor_register");
    assert!(!home.exists());
    let (code, refused) = run(&["doctor", "--fix", "--only", "plugin.claude.marketplace"]);
    assert_eq!(code, 1, "{refused}");
    assert!(
        refused["fix"]["refused"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("--yes")
    );
    assert!(
        !box_root
            .join(".claude/plugins/known_marketplaces.json")
            .exists()
    );
    std::fs::remove_dir_all(&box_root).unwrap();
}
