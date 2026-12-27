use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, project: Option<&Path>, home: Option<&Path>, url: Option<&str>) -> Value {
    let mut command = Command::new(binary);
    command.arg("operating-status").env_remove("MOONRAKER_URL");
    if let Some(url) = url {
        command.env("MOONRAKER_URL", url);
    }
    if let Some(project) = project {
        command.arg("--project").arg(project);
    }
    if let Some(home) = home {
        command.env("HOME", home);
    }
    let output = command.arg("--json").output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut payload: Value = serde_json::from_slice(&output.stdout).unwrap();
    payload.as_object_mut().unwrap().remove("meta");
    payload
}

#[test]
fn operating_status_uses_only_explicit_configuration_without_printer_contact() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let launcher = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    assert_eq!(
        run(&launcher, None, None, None),
        run(rust, None, None, None)
    );

    let root = std::env::temp_dir().join(format!("3dp-rs-operating-{}", uuid::Uuid::new_v4()));
    let home = root.join("home");
    let project = root.join("project");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(project.join("qa")).unwrap();
    fs::write(
        project.join("qa/arrival.json"),
        serde_json::to_vec(&json!({
            "klippy_state":"ready","nozzle_mm":0.4,"box_count":0,"scope":"historical fixture"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        home.join(".claude.json"),
        serde_json::to_vec(&json!({
            "mcpServers":{"klipper":{"env":{"MOONRAKER_URL":"http://QIDI_Q2_IP:7125"}}}
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "[mcp_servers.print3d.env]\nPRINTER_HOST = '192.0.2.1'\n",
    )
    .unwrap();
    let expected = run(&launcher, Some(&project), Some(&home), None);
    let actual = run(rust, Some(&project), Some(&home), None);
    assert_eq!(actual, expected);
    assert_eq!(actual["printer_contacted"], false);
    assert_eq!(actual["arrival_evidence"][0]["historical_only"], true);
    assert!(
        actual["runtime_configuration"]["klipper"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        actual["runtime_configuration"]["print3d"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    for (url, configured) in [
        ("http://192.0.2.2:7125", true),
        ("http://user:secret@192.0.2.2:7125", false),
        ("http://QIDI_Q2_IP:7125", false),
    ] {
        let result = run(rust, Some(&project), Some(&home), Some(url));
        assert_eq!(
            result["runtime_configuration"]["klipper"][0]["configured"],
            configured
        );
        assert_eq!(result["printer_contacted"], false);
        let text = result.to_string();
        assert!(!text.contains("secret") && !text.contains("192.0.2.2"));
    }
    fs::remove_dir_all(root).unwrap();
}
