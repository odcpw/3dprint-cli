//! Real CLI edit chain over an analytic STL and native document store.
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let base = std::env::var_os("FMODELLER_TEST_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::temp_dir().join("3dp-modeller-edit-tests"));
        fs::create_dir_all(&base).unwrap();
        let root = base.join(format!("cli-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Self(fs::canonicalize(root).unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, value: &Value) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
        path
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

fn run(args: &[&str]) -> (i32, Value, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(args)
        .env("SOURCE_DATE_EPOCH", "1790467200")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let body: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{error}: stdout={} stderr={stderr}",
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(body["schema"], "3dp/1", "{body} {stderr}");
    assert!(body["ok"].is_boolean(), "{body} {stderr}");
    assert!(body.get("errors").is_none(), "{body} {stderr}");
    let code = output.status.code().expect("CLI should exit normally");
    if code != 0 {
        assert!(body["error"].is_object(), "{body} {stderr}");
        assert!(
            body["recovery"].as_array().is_some_and(|r| !r.is_empty()),
            "{body} {stderr}"
        );
    }
    (code, body, stderr)
}
fn succeeded(result: (i32, Value, String)) -> Value {
    let (code, body, stderr) = result;
    assert_eq!(code, 0, "{body} {stderr}");
    assert_eq!(body["ok"], true, "{body} {stderr}");
    body
}
fn refused(result: (i32, Value, String), exit: i32, code: &str, field: Option<&str>) {
    let (actual, body, stderr) = result;
    assert_eq!(actual, exit, "{body} {stderr}");
    assert_eq!(body["error"]["code"], code, "{body} {stderr}");
    if let Some(field) = field {
        assert_eq!(body["error"]["field"], field, "{body} {stderr}");
    }
}
fn binding(value: &Value) -> Value {
    json!({"document_id":value["document_id"], "revision":value["revision"],
           "revision_sha256":value["revision_sha256"]})
}
fn status(document: &Path) -> Value {
    succeeded(run(&[
        "model",
        "status",
        "--document",
        document.to_str().unwrap(),
    ]))["document"]
        .clone()
}
fn observe(document: &Path, model: &Value) -> Value {
    succeeded(run(&[
        "model",
        "observe",
        "--document",
        document.to_str().unwrap(),
        "--revision",
        model["revision"].as_str().unwrap(),
    ]))
}
fn select_first(s: &Scratch, document: &Path, model: &Value, name: &str, z: f64) -> Value {
    let request = s.write(
        name,
        &json!({
            "schema":"3dp/model-selection-request/1", "model":model,
            "query":{"kind":"bounds", "frame":"world", "lo_mm":[-1.0,-1.0,z-1.0],
                     "hi_mm":[3.0,2.0,z+1.0], "rule":"all_corners"}
        }),
    );
    let selected = succeeded(run(&[
        "model",
        "select",
        "--document",
        document.to_str().unwrap(),
        "--request",
        request.to_str().unwrap(),
    ]));
    assert_eq!(selected["report"]["faces"], 1, "{selected}");
    assert_eq!(selected["selection"]["model"], model.clone(), "{selected}");
    selected["selection"].clone()
}
fn move_first(selection: &Value, id: &str, z_mm: f64) -> Value {
    json!({"id":id, "selection":{"kind":"stored", "selection":selection},
           "edit":{"kind":"transform", "parameters":{"kind":"translate",
                   "delta_mm":[0.0,0.0,z_mm], "connectivity":"indexed"}}})
}
fn edit_request(id: &str, parent: &Value, operations: Vec<Value>, propose: bool) -> Value {
    json!({"schema":"3dp/model-edit-request/1", "request_id":id,
           "expected_parent":parent, "operations":operations, "propose":propose})
}
fn edit(document: &Path, request: &Path) -> (i32, Value, String) {
    run(&[
        "model",
        "edit",
        "--document",
        document.to_str().unwrap(),
        "--request",
        request.to_str().unwrap(),
    ])
}
fn record(document: &Path, model: &Value) -> Value {
    let path = document
        .join("revisions")
        .join(model["revision"].as_str().unwrap())
        .join("record.json");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn positions_blob(document: &Path, record: &Value) -> Vec<u8> {
    let reference = &record["meshes"][0]["positions"];
    assert_eq!(reference["kind"], "positions");
    assert_eq!(reference["component_type"], "f64");
    assert_eq!(reference["arity"], 3);
    let relative = reference["path"].as_str().unwrap();
    assert!(relative.starts_with("blobs/"));
    let bytes = fs::read(document.join(relative)).unwrap();
    assert_eq!(
        bytes.len() as u64,
        reference["byte_length"].as_u64().unwrap()
    );
    bytes
}
fn points(bytes: &[u8]) -> Vec<[f64; 3]> {
    assert_eq!(bytes.len() % 24, 0);
    let mut out = bytes
        .chunks_exact(24)
        .map(|row| {
            [0, 1, 2]
                .map(|axis| f64::from_le_bytes(row[axis * 8..axis * 8 + 8].try_into().unwrap()))
        })
        .collect::<Vec<_>>();
    out.sort_by(|a, b| {
        a[0].total_cmp(&b[0])
            .then(a[1].total_cmp(&b[1]))
            .then(a[2].total_cmp(&b[2]))
    });
    out
}
fn expected_points(first_z: f64) -> Vec<[f64; 3]> {
    vec![
        [0.0, 0.0, first_z],
        [0.0, 1.0, first_z],
        [2.0, 0.0, first_z],
        [10.0, 0.0, 0.0],
        [10.0, 1.0, 0.0],
        [12.0, 0.0, 0.0],
    ]
}
const STL: &[u8] = b"solid two\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 2 0 0\nvertex 0 1 0\nendloop\nendfacet\nfacet normal 0 0 1\nouter loop\nvertex 10 0 0\nvertex 12 0 0\nvertex 10 1 0\nendloop\nendfacet\nendsolid two\n";

#[test]
fn native_edit_request_chain_reopens_replays_proposes_accepts_and_undoes() {
    let s = Scratch::new();
    let source = s.path("two.stl");
    fs::write(&source, STL).unwrap();
    let document = s.path("native-model");
    let imported = succeeded(run(&[
        "model",
        "import",
        "--source",
        source.to_str().unwrap(),
        "--document",
        document.to_str().unwrap(),
        "--stl-unit-mm",
        "1",
    ]));
    let r1 = binding(&imported["document"]);
    assert_eq!(binding(&status(&document)), r1);
    let r1_record = record(&document, &r1);
    assert_eq!(
        points(&positions_blob(&document, &r1_record)),
        expected_points(0.0)
    );

    let selected_r1 = select_first(&s, &document, &r1, "select-r1.json", 0.0);
    let accepted_request = edit_request(
        "move-first-accepted",
        &r1,
        vec![move_first(&selected_r1, "lift", 2.0)],
        false,
    );
    let accepted_path = s.write("edit-accepted.json", &accepted_request);
    let accepted = succeeded(edit(&document, &accepted_path));
    let r2 = accepted["model"].clone();
    assert_ne!(r2, r1);
    assert_eq!(accepted["current_head"], r2);
    assert_eq!(accepted["edit"]["action"], "edit");
    assert_eq!(binding(&status(&document)), r2);
    let r2_record = record(&document, &r2);
    let r2_blob = positions_blob(&document, &r2_record);
    assert_eq!(points(&r2_blob), expected_points(2.0));
    let observed = observe(&document, &r2);
    assert_eq!(observed["revision_sha256"], r2["revision_sha256"]);
    assert_eq!(
        observed["summary"]["world_bounds"]["min"],
        json!([0.0, 0.0, 0.0])
    );
    assert_eq!(
        observed["summary"]["world_bounds"]["max"],
        json!([12.0, 1.0, 2.0])
    );

    let manifest_after_edit = fs::read(document.join("model.json")).unwrap();
    let replay = succeeded(edit(&document, &accepted_path));
    assert_eq!(replay["model"], r2);
    assert_eq!(replay["current_head"], r2);
    assert_eq!(replay["edit"]["replayed"], true);
    assert_eq!(
        fs::read(document.join("model.json")).unwrap(),
        manifest_after_edit
    );

    let mut changed = accepted_request.clone();
    changed["operations"][0]["edit"]["parameters"]["delta_mm"] = json!([0.0, 0.0, 3.0]);
    let changed_path = s.write("edit-same-id-changed.json", &changed);
    refused(
        edit(&document, &changed_path),
        5,
        "model_parent_conflict",
        None,
    );
    let stale = edit_request(
        "move-stale-parent",
        &r1,
        vec![move_first(&selected_r1, "lift", 1.0)],
        false,
    );
    let stale_path = s.write("edit-stale.json", &stale);
    refused(
        edit(&document, &stale_path),
        5,
        "model_parent_conflict",
        Some("expected_parent"),
    );
    assert_eq!(
        fs::read(document.join("model.json")).unwrap(),
        manifest_after_edit
    );

    let selected_r2 = select_first(&s, &document, &r2, "select-r2.json", 2.0);
    let failed_batch = edit_request(
        "later-op-fails",
        &r2,
        vec![
            move_first(&selected_r2, "valid-first", 1.0),
            json!({"id":"invalid-second", "selection":{"kind":"stored","selection":selected_r2},
               "edit":{"kind":"transform", "parameters":{"kind":"scale",
                       "factors":[-1.0,1.0,1.0], "pivot_mm":[0.0,0.0,0.0]}}}),
        ],
        false,
    );
    let failed_path = s.write("edit-later-fails.json", &failed_batch);
    refused(
        edit(&document, &failed_path),
        2,
        "edit_invalid",
        Some("factors"),
    );
    assert_eq!(binding(&status(&document)), r2);
    assert_eq!(
        fs::read(document.join("model.json")).unwrap(),
        manifest_after_edit
    );

    let mut unknown = failed_batch.clone();
    unknown["request_id"] = json!("unknown-field");
    unknown["misspelled_budget"] = json!(1);
    let unknown_path = s.write("edit-unknown-field.json", &unknown);
    refused(
        edit(&document, &unknown_path),
        2,
        "invalid_model_request",
        Some("request"),
    );
    assert_eq!(
        fs::read(document.join("model.json")).unwrap(),
        manifest_after_edit
    );

    let proposal_request = edit_request(
        "move-first-proposed",
        &r2,
        vec![move_first(&selected_r2, "lift-again", 3.0)],
        true,
    );
    let proposal_path = s.write("edit-propose.json", &proposal_request);
    let proposed = succeeded(edit(&document, &proposal_path));
    let proposal = proposed["model"].clone();
    assert_ne!(proposal, r2);
    assert_eq!(proposed["current_head"], r2);
    assert_eq!(proposed["edit"]["action"], "propose");
    assert_eq!(binding(&status(&document)), r2);
    assert_eq!(
        points(&positions_blob(&document, &record(&document, &proposal))),
        expected_points(5.0)
    );
    assert_eq!(
        observe(&document, &proposal)["summary"]["world_bounds"]["max"],
        json!([12.0, 1.0, 5.0])
    );

    let accept_path = s.write(
        "accept.json",
        &json!({
            "schema":"3dp/model-accept-request/1", "request_id":"accept-exact-proposal",
            "expected_parent":r2, "proposal":proposal
        }),
    );
    let accepted_proposal = succeeded(run(&[
        "model",
        "accept",
        "--document",
        document.to_str().unwrap(),
        "--request",
        accept_path.to_str().unwrap(),
    ]));
    assert_eq!(accepted_proposal["model"], proposal);
    assert_eq!(accepted_proposal["current_head"], proposal);
    assert_eq!(accepted_proposal["edit"]["action"], "accept");
    assert_eq!(binding(&status(&document)), proposal);

    let undo_path = s.write(
        "undo.json",
        &json!({
            "schema":"3dp/model-undo-request/1", "request_id":"undo-exact-proposal",
            "expected_parent":proposal
        }),
    );
    let undone = succeeded(run(&[
        "model",
        "undo",
        "--document",
        document.to_str().unwrap(),
        "--request",
        undo_path.to_str().unwrap(),
    ]));
    let restored = undone["model"].clone();
    assert_ne!(restored, proposal, "undo publishes a new revision");
    assert_ne!(restored, r2, "undo publishes a new revision");
    assert_eq!(undone["current_head"], restored);
    assert_eq!(undone["edit"]["action"], "undo");
    assert_eq!(binding(&status(&document)), restored);
    let restored_record = record(&document, &restored);
    assert_eq!(restored_record["meshes"], r2_record["meshes"]);
    assert_eq!(restored_record["objects"], r2_record["objects"]);
    assert_eq!(restored_record["source"], r2_record["source"]);
    assert_eq!(positions_blob(&document, &restored_record), r2_blob);
    assert_eq!(
        observe(&document, &restored)["summary"]["world_bounds"]["max"],
        json!([12.0, 1.0, 2.0])
    );
    assert_eq!(fs::read(&source).unwrap().as_slice(), STL);
}
