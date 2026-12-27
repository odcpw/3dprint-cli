use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use threedp_rs::{evidence, jobs, status};

fn temporary_job(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("3dp-rs-{label}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    root
}

fn job_spec(root: &Path, height: u64) -> Value {
    evidence::write_json(
        &root.join("job.json"),
        &json!({"schema":"3dp/job/1","height_mm":height,"references":{}}),
    )
    .unwrap();
    json!(evidence::artifact(&root.join("job.json")).unwrap())
}

fn attempt(root: &Path, id: &str, body: &Value) {
    let directory = root.join("attempts").join(id);
    fs::create_dir_all(&directory).unwrap();
    evidence::write_json(&directory.join("result.json"), body).unwrap();
}

fn completed_candidate(root: &Path, id: &str, mesh: &str, job: &Value) -> Value {
    fs::write(root.join(mesh), format!("geometry for {id}")).unwrap();
    let candidate =
        json!({"id":id,"mesh":evidence::artifact(&root.join(mesh)).unwrap(),"checks_passed":true});
    attempt(
        root,
        id,
        &json!({"schema":"3dp/attempt/1","attempt":id,"command":"import","parameters":{},"ok":true,"state":"completed","job_spec":job,"candidate":candidate}),
    );
    candidate
}

fn cli(args: &[&str]) -> (i32, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[test]
fn dependency_keys_are_stable_for_unicode_and_object_order() {
    let inputs = json!({"Grüezi 🖨️": [1.0, true, null], "nested": {"z": 2, "a": "ä"}});
    assert_eq!(
        jobs::dependency_key(&inputs),
        "63db5bedf20335b09b934aa716df2e15bde0e59f5546efb9cb42936f5118a0bf"
    );
    let reordered = json!({"nested":{"a":"ä","z":2},"Grüezi 🖨️":[1.0,true,null]});
    assert_eq!(
        jobs::dependency_key(&inputs),
        jobs::dependency_key(&reordered)
    );
    let binding = jobs::bind(&inputs).unwrap();
    assert_eq!(binding["schema"], "3dp/dependencies/1");
    assert_eq!(jobs::stale_reason(&binding, &inputs), None);
    assert_eq!(
        jobs::stale_reason(&binding, &json!({"nested":{"a":"changed"}})),
        Some("Operation inputs, policy or implementation changed.".to_owned())
    );
}

#[test]
fn history_distinguishes_completed_pending_and_corrupt_attempts() {
    let root = temporary_job("history");
    let job = job_spec(&root, 100);
    let candidate = completed_candidate(&root, "0001-import", "mesh.stl", &job);
    let pending = root.join("attempts/0002-repair");
    fs::create_dir_all(&pending).unwrap();
    evidence::write_json(
        &pending.join("start.json"),
        &json!({"schema":"3dp/attempt/1","attempt":"0002-repair","command":"repair","parameters":{},"ok":false,"state":"running","job_spec":job}),
    )
    .unwrap();
    fs::write(pending.join(".result.json.pending"), b"unfinished").unwrap();
    attempt(&root, "0003-broken", &json!({"schema":"wrong"}));

    let (loaded_root, loaded_spec) = jobs::load(&root).unwrap();
    assert_eq!(loaded_root, root);
    assert_eq!(loaded_spec["schema"], "3dp/job/1");
    let records = jobs::records(&root).unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["state"], "completed");
    assert_eq!(records[1]["state"], "pending");
    assert_eq!(records[1]["ok"], false);
    assert_eq!(
        records[1]["unpublished_records"].as_array().unwrap().len(),
        1
    );
    assert_eq!(records[2]["state"], "corrupt");
    assert_eq!(records[2]["error"]["code"], "invalid_attempt");
    assert_eq!(jobs::current(&root).unwrap(), candidate);

    let report = status::report(&root, true, 20).unwrap();
    assert_eq!(report["attempt_count"], 3);
    assert_eq!(report["selected"], "0001-import");
    assert_eq!(report["history_healthy"], false);
    assert_eq!(report["uncompleted_attempts"], json!(["0002-repair"]));
    assert_eq!(report["history_problems"].as_array().unwrap().len(), 2);
    assert_eq!(report["history"].as_array().unwrap().len(), 3);

    fs::write(root.join("mesh.stl"), b"changed geometry").unwrap();
    assert_eq!(jobs::current(&root).unwrap_err().code, "artifact_changed");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn select_appends_success_and_refusal_without_rewriting_candidates() {
    let root = temporary_job("select");
    let job = job_spec(&root, 100);
    let original = completed_candidate(&root, "0001-import", "mesh-a.stl", &job);
    fs::write(root.join("mesh-b.stl"), b"newer geometry").unwrap();
    let newer = json!({"id":"0002-repair","mesh":evidence::artifact(&root.join("mesh-b.stl")).unwrap(),"parent":"0001-import","parent_mesh":original["mesh"],"checks_passed":true});
    attempt(
        &root,
        "0002-repair",
        &json!({"schema":"3dp/attempt/1","attempt":"0002-repair","command":"repair","parameters":{},"ok":true,"state":"completed","job_spec":job,"candidate":newer}),
    );
    assert_eq!(jobs::current(&root).unwrap()["id"], "0002-repair");
    let path = root.to_str().unwrap();
    let (code, selected) = cli(&["select", path, "--attempt", "0001-import"]);
    assert_eq!(code, 0);
    assert_eq!(selected["ok"], true);
    assert_eq!(selected["candidate"]["id"], "0001-import");
    assert_eq!(jobs::current(&root).unwrap()["id"], "0001-import");
    let result: Value =
        serde_json::from_slice(&fs::read(root.join("attempts/0003-select/result.json")).unwrap())
            .unwrap();
    assert_eq!(result["state"], "completed");
    assert_eq!(result["selected_candidate"]["id"], "0002-repair");
    assert_eq!(result["candidate"]["mesh"], original["mesh"]);

    let (code, refused) = cli(&["select", path, "--attempt", "does-not-exist"]);
    assert_eq!(code, 1);
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["error"]["code"], "unknown_candidate");
    let failed: Value =
        serde_json::from_slice(&fs::read(root.join("attempts/0004-select/result.json")).unwrap())
            .unwrap();
    assert_eq!(failed["state"], "failed");
    assert_eq!(failed["error"]["code"], "unknown_candidate");
    assert_eq!(jobs::current(&root).unwrap()["id"], "0001-import");
    assert_eq!(jobs::records(&root).unwrap().len(), 4);

    let (code, report) = cli(&["status", path, "--history", "--limit", "2"]);
    assert_eq!(code, 0);
    assert_eq!(report["selected"], "0001-import");
    assert_eq!(report["attempt_count"], 4);
    assert_eq!(report["history"].as_array().unwrap().len(), 2);
    assert_eq!(report["history"][0]["attempt"], "0003-select");
    assert_eq!(report["history"][1]["attempt"], "0004-select");
    let (code, invalid) = cli(&["status", path, "--limit", "0"]);
    assert_eq!(code, 2);
    assert_eq!(invalid["error"]["code"], "invalid_limit");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn pending_status_and_generation_recovery_keep_exact_prompt_identity() {
    let root = temporary_job("pending");
    let job = job_spec(&root, 100);
    let first = root.join("attempts/0001-import");
    fs::create_dir_all(&first).unwrap();
    evidence::write_json(
        &first.join("start.json"),
        &json!({"schema":"3dp/attempt/1","attempt":"0001-import","command":"import","parameters":{},"ok":false,"state":"running","job_spec":job}),
    )
    .unwrap();
    let report = status::report(&root, true, 20).unwrap();
    assert_eq!(report["candidate"], Value::Null);
    assert_eq!(report["attempt_count"], 1);
    assert_eq!(report["uncompleted_attempts"], json!(["0001-import"]));
    assert_eq!(report["history_healthy"], false);
    assert_eq!(report["history"][0]["state"], "pending");

    let generation = root.join("attempts/0002-generate/generation");
    fs::create_dir_all(&generation).unwrap();
    evidence::write_json(
        &generation.join("0001-submitted.json"),
        &json!({"schema":"3dp/generation-event/1","state":"submitted","prompt_id":"owned-prompt-7"}),
    )
    .unwrap();
    attempt(
        &root,
        "0002-generate",
        &json!({"schema":"3dp/attempt/1","attempt":"0002-generate","command":"generate","parameters":{"recipe":{"path":"/tmp/intent.json","sha256":"a".repeat(64)},"server":"http://127.0.0.1:8190","output_root":"/tmp/worker-output"},"ok":false,"state":"failed","job_spec":job,"error":{"code":"generation_wait_timeout","message":"wait expired"}}),
    );
    let guide = status::guide(&root, "3dp").unwrap();
    assert_eq!(guide["status"]["candidate"], Value::Null);
    assert_eq!(
        guide["status"]["generation_recovery"]["attempt"],
        "0002-generate"
    );
    assert_eq!(
        guide["status"]["generation_recovery"]["prompt_id"],
        "owned-prompt-7"
    );
    assert_eq!(
        guide["status"]["generation_recovery"]["last_state"],
        "submitted"
    );
    assert_eq!(
        guide["status"]["generation_recovery"]["resubmission_automatic"],
        false
    );
    assert!(!guide["actions"].as_array().unwrap().iter().any(|action| {
        action["argv"]
            .as_array()
            .is_some_and(|argv| argv.iter().any(|arg| arg == "--resume"))
    }));
    assert!(guide["status"]["generation_recovery"]["note"].as_str().unwrap().contains("no longer available"));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn status_rechecks_geometry_binding_and_rejects_legacy_outputs() {
    let root = temporary_job("binding");
    let job = job_spec(&root, 100);
    fs::write(root.join("mesh.stl"), b"geometry for checks").unwrap();
    let mesh = evidence::artifact(&root.join("mesh.stl")).unwrap();
    for name in ["inspection", "export_check"] {
        evidence::write_json(
            &root.join(format!("{name}.json")),
            &json!({"ok":true,"source_sha256":mesh.sha256}),
        )
        .unwrap();
    }
    let mut candidate = json!({
        "id":"0001-import","mesh":mesh,"checks_passed":true,
        "inspection":evidence::artifact(&root.join("inspection.json")).unwrap(),
        "export_check":evidence::artifact(&root.join("export_check.json")).unwrap()
    });
    let inputs = status::check_inputs(&candidate, &json!(100)).unwrap();
    candidate["check_dependencies"] = jobs::bind(&inputs).unwrap();
    attempt(
        &root,
        "0001-import",
        &json!({"schema":"3dp/attempt/1","attempt":"0001-import","command":"import","parameters":{},"ok":true,"state":"completed","job_spec":job,"candidate":candidate}),
    );
    let fresh = status::report(&root, false, 20).unwrap();
    assert_eq!(fresh["checks_stale_reason"], Value::Null);
    assert_eq!(fresh["next"], json!(["review", "colours", "slice"]));
    assert_eq!(fresh["selected"], "0001-import");

    let colour = json!({"candidate_id":"0001-import"});
    attempt(
        &root,
        "0002-colours",
        &json!({"schema":"3dp/attempt/1","attempt":"0002-colours","command":"colours","parameters":{},"ok":true,"state":"completed","job_spec":job,"colours":colour}),
    );
    attempt(
        &root,
        "0003-slice",
        &json!({"schema":"3dp/attempt/1","attempt":"0003-slice","command":"slice","parameters":{},"ok":true,"state":"completed","job_spec":job,"slice":{"candidate_id":"0001-import","mode":"single","filaments":["white"]}}),
    );
    let report = status::report(&root, false, 20).unwrap();
    assert_eq!(report["colours"], Value::Null);
    assert_eq!(report["latest_slice"], Value::Null);
    assert_eq!(
        report["stale_outputs"]["colours"],
        "Legacy colour result has no candidate/source/rule binding."
    );
    assert_eq!(
        report["stale_outputs"]["slice"],
        "Legacy slice lacks mapping/profile dependencies; reslice."
    );

    fs::write(
        root.join("job.json"),
        serde_json::to_vec(&json!({"schema":"3dp/job/1","height_mm":101,"references":{}})).unwrap(),
    )
    .unwrap();
    let stale = status::report(&root, false, 20).unwrap();
    assert_eq!(
        stale["checks_stale_reason"],
        "Operation inputs, policy or implementation changed."
    );
    assert_eq!(stale["next"], json!(["inspect"]));
    fs::remove_dir_all(root).unwrap();
}
