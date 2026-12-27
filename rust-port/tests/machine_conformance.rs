use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use threedp_rs::machine::MachineContext;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    directory: PathBuf,
    profile: PathBuf,
    real: PathBuf,
    context: MachineContext,
}

impl Fixture {
    fn new() -> Self {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let directory =
            std::env::temp_dir().join(format!("3dp-rs-machine-{}-{sequence}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let real = directory.join("interpreter");
        fs::write(&real, b"fixture, deliberately not executable").unwrap();
        let profile = directory.join("fixture.toml");
        fs::write(
            &profile,
            format!(
                r#"schema = "3dp/machine/1"
host = "fixture"

[interpreters.present]
paths = ["{}"]
provides = ["fixture_module"]

[interpreters.absent]
paths = ["/nonexistent/one/python", "/nonexistent/two/python"]

[engines.present]
paths = ["{}"]

[resources.absent]
paths = ["/nonexistent/font.ttf"]
"#,
                real.display(),
                real.display()
            ),
        )
        .unwrap();
        let mut environment: HashMap<String, String> = std::env::vars().collect();
        environment.insert(
            "THREEDP_MACHINE_PROFILE".to_owned(),
            profile.display().to_string(),
        );
        let context = MachineContext {
            profile_dir: directory.clone(),
            system_hostname: "fixture.local".to_owned(),
            environment,
        };
        Self {
            directory,
            profile,
            real,
            context,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.directory).unwrap();
    }
}

#[test]
fn present_absent_and_undeclared_roles_follow_exit_dictionary() {
    let fixture = Fixture::new();
    assert_eq!(fixture.context.hostname(), "fixture");
    assert_eq!(
        fixture
            .context
            .resolve("interpreters", "present", None, true)
            .unwrap(),
        Some(fixture.real.clone())
    );
    assert_eq!(
        fixture
            .context
            .resolve("engines", "present", None, true)
            .unwrap(),
        Some(fixture.real.clone())
    );
    assert_eq!(
        fixture
            .context
            .resolve("interpreters", "absent", None, false)
            .unwrap(),
        None
    );
    let absent = fixture
        .context
        .resolve("interpreters", "absent", None, true)
        .unwrap_err();
    assert_eq!(
        (absent.code, absent.exit_code, absent.field.as_str()),
        ("environment_unavailable", 3, "interpreters.absent")
    );
    assert!(absent.message.contains("/nonexistent/one/python"));
    assert!(absent.message.contains("/nonexistent/two/python"));
    let undeclared = fixture
        .context
        .resolve("interpreters", "mesh", None, true)
        .unwrap_err();
    assert!(
        undeclared
            .message
            .contains(&fixture.profile.display().to_string())
    );
    assert!(!undeclared.hint.is_empty());
}

#[test]
fn overrides_win_and_missing_overrides_do_not_fall_back() {
    let mut fixture = Fixture::new();
    fixture.context.environment.insert(
        "THREEDP_INTERPRETER_ABSENT".to_owned(),
        fixture.real.display().to_string(),
    );
    assert_eq!(
        fixture
            .context
            .resolve("interpreters", "absent", None, true)
            .unwrap(),
        Some(fixture.real.clone())
    );
    fixture.context.environment.insert(
        "THREEDP_INTERPRETER_ABSENT".to_owned(),
        "/nonexistent/typo".to_owned(),
    );
    let error = fixture
        .context
        .resolve("interpreters", "absent", None, true)
        .unwrap_err();
    assert!(error.message.contains("THREEDP_INTERPRETER_ABSENT"));
    assert!(error.message.contains("/nonexistent/typo"));
}

#[test]
fn rejects_wrong_schema_and_invalid_toml() {
    let fixture = Fixture::new();
    fs::write(&fixture.profile, "schema = \"3dp/machine/999\"\n").unwrap();
    let error = fixture.context.load(None).unwrap_err();
    assert_eq!(error.exit_code, 3);
    assert!(error.message.contains("3dp/machine/1"));
    fs::write(
        &fixture.profile,
        "schema = \"3dp/machine/1\"\n[interpreters.oops\n",
    )
    .unwrap();
    assert_eq!(fixture.context.load(None).unwrap_err().exit_code, 3);
}

#[test]
fn project_base_uses_ordered_overrides_and_profile() {
    let mut fixture = Fixture::new();
    fixture.context.environment.remove("THREEDP_PROJECT_BASE");
    fixture
        .context
        .environment
        .remove("KICAD_MCP_PROJECTS_BASE");
    fixture.context.environment.insert(
        if cfg!(windows) { "USERPROFILE" } else { "HOME" }.to_owned(),
        fixture.directory.display().to_string(),
    );
    assert_eq!(
        fixture.context.project_base(),
        fixture.directory.join("Projects/print")
    );
    fixture.context.environment.insert(
        "KICAD_MCP_PROJECTS_BASE".to_owned(),
        "/tmp/kicad".to_owned(),
    );
    assert_eq!(fixture.context.project_base(), fixture.directory.join("Projects/print"));
    fixture
        .context
        .environment
        .insert("THREEDP_PROJECT_BASE".to_owned(), "/tmp/3dp".to_owned());
    assert_eq!(fixture.context.project_base(), Path::new("/tmp/3dp"));
}

#[test]
fn local_profile_works_on_an_unknown_host_and_explicit_override_wins() {
    let mut fixture = Fixture::new();
    fixture
        .context
        .environment
        .remove("THREEDP_MACHINE_PROFILE");
    fixture.context.profile_dir = fixture.directory.join("profiles/machines");
    fixture.context.environment.remove("THREEDP_MACHINE");
    fs::create_dir_all(&fixture.context.profile_dir).unwrap();
    fs::create_dir(fixture.directory.join(".local")).unwrap();
    let local = fixture.directory.join(".local/machine.toml");
    fs::copy(&fixture.profile, &local).unwrap();
    assert_eq!(
        fixture.context.load(None).unwrap()["host"].as_str(),
        Some("fixture")
    );
    assert_eq!(
        fixture
            .context
            .resolve("engines", "present", None, true)
            .unwrap(),
        Some(fixture.real.clone())
    );
    fs::write(&local, "schema = \"3dp/machine/1\"\nhost = \"other-machine\"\n").unwrap();
    assert_eq!(fixture.context.load(None).unwrap_err().exit_code, 3);
    #[cfg(unix)]
    {
        fs::copy(&fixture.profile, fixture.context.profile_dir.join("fixture.toml")).unwrap();
        fs::remove_file(&local).unwrap();
        std::os::unix::fs::symlink(fixture.directory.join("missing-private-profile"), &local).unwrap();
        let failure = fixture.context.load(None).unwrap_err();
        assert_eq!(failure.field, local.display().to_string());
        assert!(local.is_symlink());
    }
    fixture.context.environment.insert(
        "THREEDP_MACHINE_PROFILE".to_owned(),
        fixture.profile.display().to_string(),
    );
    assert!(fixture.context.load(None).is_ok());
    fixture.context.environment.insert(
        "THREEDP_MACHINE_PROFILE".to_owned(),
        fixture.directory.join("missing.toml").display().to_string(),
    );
    assert_eq!(fixture.context.load(None).unwrap_err().exit_code, 3);
}

#[test]
fn refusal_messages_match_python_reference() {
    let fixture = Fixture::new();
    fs::write(
        fixture.directory.join("worker.toml"),
        "schema = \"3dp/machine/1\"\n[interpreters.mesh]\npaths = [\"/opt/mesh/bin/python\"]\n",
    )
    .unwrap();
    let context = &fixture.context;
    let expected: Value =
        serde_json::from_str(&include_str!("fixtures/machine-refusals.json").replace(
            "{profile}",
            &fixture.profile.display().to_string().replace('\\', "\\\\"),
        ))
        .unwrap();
    for role in ["absent", "mesh"] {
        let failure = context
            .resolve("interpreters", role, None, true)
            .unwrap_err();
        let actual = json!({
            "code": failure.code, "exit_code": failure.exit_code,
            "message": failure.message, "hint": failure.hint, "field": failure.field,
        });
        assert_eq!(actual, expected[role], "{role}");
    }
}
