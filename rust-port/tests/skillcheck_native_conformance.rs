use std::path::PathBuf;
use threedp_rs::skillcheck_native;

#[test]
fn bundled_skills_have_no_native_structural_errors() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .canonicalize()
        .unwrap();
    let tree = root.join("plugin/skills");
    let mut failures = Vec::new();
    for entry in std::fs::read_dir(&tree).unwrap().flatten() {
        let path = entry.path();
        if !path.join("SKILL.md").is_file() {
            continue;
        }
        let findings = skillcheck_native::check_skill(&root, &path, true);
        failures.extend(findings.into_iter().filter(|v| v.level == "error"));
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
