use std::fs;
use std::process::Command;
use threedp_rs::doctor::{self, Depth, Options};

#[test]
fn optional_volume_is_skipped_until_configured_and_missing_volume_is_reported() {
    let root = std::env::temp_dir().join(format!("3dp-doctor-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join(".local")).unwrap();
    fs::write(root.join(".local/machine.toml"), "schema = \"3dp/machine/1\"\n").unwrap();
    let catalog = doctor::inventory(&root);
    let rows = catalog["detectors"].as_array().unwrap();
    assert!(!rows.is_empty());
    let mut ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), rows.len());
    let result = doctor::run(
        &root,
        &Options {
            only: Some("env.hdd_mount".to_owned()),
            depth: Depth::Quick,
            no_artifacts: true,
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(result.payload["summary"]["detectors"], rows.len());
    assert_eq!(result.payload["summary"]["ran"], 0);
    assert_eq!(result.payload["artifacts"]["written"], false);
    let checked = result.payload["detectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "env.hdd_mount")
        .unwrap();
    assert_eq!(checked["status"], "skip");
    assert!(!checked["summary"].as_str().unwrap().contains("not selected"));
    assert!(
        result.payload["detectors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["summary"] == "not selected by --only")
    );
    let error = doctor::run(
        &root,
        &Options {
            only: Some("mcp".to_owned()),
            no_artifacts: true,
            ..Options::default()
        },
    )
    .unwrap_err();
    assert_eq!((error.code, error.exit_code), ("invalid_arguments", 2));
    let missing = root.join("missing-volume");
    fs::write(root.join(".local/machine.toml"), format!(
        "schema = \"3dp/machine/1\"\n[resources.hdd]\npaths = [{}]\n",
        serde_json::to_string(&missing.to_string_lossy().to_string()).unwrap()
    )).unwrap();
    let result = doctor::run(&root, &Options {
        only: Some("env.hdd_mount".to_owned()), depth: Depth::Quick, no_artifacts: true,
        ..Options::default()
    }).unwrap();
    let checked = result.payload["detectors"].as_array().unwrap().iter()
        .find(|row| row["id"] == "env.hdd_mount").unwrap();
    assert_eq!(checked["status"], "fail");
    assert_eq!(checked["evidence"]["path"], missing.to_string_lossy().to_string());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn configured_codex_home_checks_skill_cache_and_ignores_legacy_server_settings() {
    let root = std::env::temp_dir().join(format!("3dp-doctor-plugin-{}", uuid::Uuid::new_v4()));
    let repo = root.join("repo");
    let codex = root.join("codex");
    let cache = codex.join("plugins/cache/example/example-plugin/1.0.0");
    fs::create_dir_all(repo.join(".claude-plugin")).unwrap();
    fs::create_dir_all(repo.join("plugin/.codex-plugin")).unwrap();
    fs::create_dir_all(repo.join("plugin/skills")).unwrap();
    fs::create_dir_all(repo.join("profiles")).unwrap();
    fs::write(repo.join("profiles/thresholds-default.toml"), "").unwrap();
    fs::create_dir_all(&cache).unwrap();
    fs::write(repo.join(".claude-plugin/marketplace.json"),
        r#"{"name":"example","plugins":[{"name":"example-plugin"}]}"#).unwrap();
    fs::write(repo.join("plugin/.codex-plugin/plugin.json"), r#"{"version":"1.0.0"}"#).unwrap();
    fs::write(
        repo.join("plugin/.mcp.json"),
        r#"{"mcpServers":{"demo":{"command":"missing-server","args":[]}}}"#,
    ).unwrap();
    fs::write(codex.join("config.toml"), "[plugins.\"example-plugin@example\"]\nenabled = true\n").unwrap();
    let run = || Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["doctor", "--quick", "--only", "plugin.codex.installed", "--no-artifacts"])
        .env("THREEDP_ROOT", &repo).env("HOME", &root).env("CODEX_HOME", &codex)
        .output().unwrap();
    let output = run();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let rows = body["detectors"].as_array().unwrap();
    assert!(rows.iter().all(|r| r["group"] != "mcp"));
    let codex_row = rows.iter().find(|r| r["id"] == "plugin.codex.installed").unwrap();
    assert_eq!(codex_row["status"], "pass");
    assert_eq!(codex_row["evidence"]["cache"], cache.to_string_lossy().to_string());
    fs::remove_dir(&cache).unwrap();
    let output = run();
    assert_eq!(output.status.code(), Some(1));
    let body: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(body["findings"].as_array().unwrap().iter().any(|f|
        f["id"] == "plugin.codex.installed" && f["evidence"]["cache_present"] == false));
    fs::remove_dir_all(root).unwrap();
}
