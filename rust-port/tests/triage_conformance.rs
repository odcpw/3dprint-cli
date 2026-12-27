use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, args: &[&str], projects: &Path, jobs: &Path) -> (i32, Value) {
    let output = Command::new(binary)
        .args(args)
        .env("THREEDP_PROJECT_BASE", projects)
        .env("THREEDP_JOB_ROOTS", jobs)
        .arg("--json")
        .output()
        .unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut value: Value = serde_json::from_slice(&output.stdout).unwrap();
    value.as_object_mut().unwrap().remove("meta");
    (output.status.code().unwrap(), value)
}

#[test]
fn triage_scans_and_selects_without_writing() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-triage-{}", uuid::Uuid::new_v4()));
    let projects = root.join("projects");
    let jobs = root.join("jobs");
    fs::create_dir_all(projects.join("needs-brief/refs")).unwrap();
    fs::create_dir_all(projects.join("needs-cad/brief")).unwrap();
    fs::write(projects.join("needs-cad/brief/brief.md"), "fixture").unwrap();
    fs::create_dir_all(jobs.join("readable/attempts/0001-import")).unwrap();
    fs::write(
        jobs.join("readable/job.json"),
        serde_json::to_vec(&json!({"height_mm":50,"palette":"white"})).unwrap(),
    )
    .unwrap();
    fs::write(
        jobs.join("readable/attempts/0001-import/result.json"),
        serde_json::to_vec(&json!({"command":"import","state":"failed"})).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(jobs.join("damaged")).unwrap();
    fs::write(jobs.join("damaged/job.json"), "{").unwrap();
    let project_name = "needs-brief";
    let project_path = projects.join(project_name);
    let job_path = jobs.join("readable");
    for args in [
        vec!["triage"],
        vec![],
        vec!["triage", "--project", project_name],
        vec!["triage", "--project", project_path.to_str().unwrap()],
        vec!["triage", job_path.to_str().unwrap()],
    ] {
        let expected = run(&python, &args, &projects, &jobs);
        let actual = run(rust, &args, &projects, &jobs);
        assert_eq!(actual, expected, "{args:?}");
    }
    let missing_project = run(rust, &["triage", "--project", "missing"], &projects, &jobs);
    assert_eq!(missing_project.0, 2);
    assert_eq!(missing_project.1["error"]["code"], "missing_workspace");
    let missing_jobs = root.join("missing-jobs");
    let expected = run(&python, &["triage"], &projects, &missing_jobs);
    let actual = run(rust, &["triage"], &projects, &missing_jobs);
    assert_eq!(actual, expected);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn triage_uses_configured_jobs_without_guessing_a_private_volume() {
    let root = std::env::temp_dir().join(format!("3dp-triage-config-{}", uuid::Uuid::new_v4()));
    let jobs = root.join("external-jobs");
    fs::create_dir_all(root.join(".local")).unwrap();
    fs::create_dir_all(root.join("plugin/skills")).unwrap();
    fs::create_dir_all(root.join("profiles")).unwrap();
    fs::write(root.join("profiles/thresholds-default.toml"), "").unwrap();
    fs::create_dir_all(jobs.join("example")).unwrap();
    fs::write(jobs.join("example/job.json"), b"{}").unwrap();
    fs::write(root.join(".local/machine.toml"), format!(
        "schema = \"3dp/machine/1\"\n[resources.jobs]\npaths = [{}]\n",
        serde_json::to_string(&jobs.to_string_lossy().to_string()).unwrap()
    )).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .arg("triage").env("THREEDP_ROOT", &root)
        .env("THREEDP_PROJECT_BASE", root.join("projects"))
        .env_remove("THREEDP_JOB_ROOTS").env_remove("THREEDP_MACHINE_PROFILE")
        .output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    let roots = result["roots"].as_array().unwrap();
    assert!(roots.iter().any(|r| r["path"] == jobs.to_string_lossy().to_string()));
    assert!(result["workspaces"].as_array().unwrap().iter().any(|w| w["name"] == "example"));
    let job_roots: Vec<_> = roots.iter().filter(|r| r["kind"] == "jobs")
        .map(|r| r["path"].as_str().unwrap()).collect();
    let local_jobs = root.join("jobs");
    assert_eq!(job_roots, vec![jobs.to_str().unwrap(), local_jobs.to_str().unwrap()]);
    fs::remove_dir_all(root).unwrap();
}
