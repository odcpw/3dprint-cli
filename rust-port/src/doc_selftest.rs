//! Small runtime smoke check of the validators carried by this Rust binary.

use crate::{
    docs_authorisation, docs_brief, docs_cad, docs_examples, docs_gcode, docs_machine, docs_other,
    docs_slice,
};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

fn validate(schema: &str, file: &Path) -> Result<Vec<Value>, String> {
    match schema {
        "3dp/brief/1" => docs_brief::validate(file, false).map(|v| v.gates),
        "3dp/cad-part/1" => docs_cad::validate(file, false).map(|v| v.gates),
        "3dp/slice-bundle/1" => docs_slice::validate(file, false).map(|v| v.gates),
        "3dp/print-authorisation/1" => docs_authorisation::validate(file, false).map(|v| v.gates),
        "3dp/machine-command/1" => docs_machine::validate(file, false).map(|v| v.gates),
        "3dp/measurement/1" | "3dp/calibration/1" | "3dp/iteration/1" => {
            docs_other::validate(file, false).map(|v| v.gates)
        }
        _ => return Err("unsupported schema".to_owned()),
    }
    .map_err(|e| format!("{}: {}", e.field, e.message))
}

pub fn run() -> Value {
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-self-test-{}", uuid::Uuid::new_v4()));
    let mut checks = 0;
    let mut failed = Vec::<String>::new();
    let mut check = |label: String, ok: bool| {
        checks += 1;
        if !ok {
            failed.push(label);
        }
    };
    if fs::create_dir_all(&root).is_err() {
        return json!({"checks":1,"failed":["temporary directory unavailable"]});
    }
    for schema in docs_examples::SCHEMAS {
        let (_, source) = docs_examples::source(schema).unwrap();
        let file = root.join(format!("{}.json", schema.split('/').nth(1).unwrap()));
        if fs::write(&file, source).is_err() {
            check(format!("example {schema} is writable"), false);
            continue;
        }
        let result = validate(schema, &file);
        check(format!("example {schema} validates"), result.is_ok());
        check(
            format!("example {schema} meets its gates"),
            result.is_ok_and(|gates| gates.iter().all(|g| g["ok"] == true)),
        );
    }
    let brief = root.join("brief.json");
    let (_, mut value) = docs_examples::example("brief").unwrap();
    value["envelope"]["x_mm"]["confidence"] = json!("unknown");
    fs::write(&brief, serde_json::to_vec(&value).unwrap()).ok();
    check(
        "unknown dimension with a number is refused".to_owned(),
        docs_brief::validate(&brief, false).is_err(),
    );
    let authorisation = root.join("print-authorisation.json");
    let (_, mut value) = docs_examples::example("print-authorisation").unwrap();
    value["confirmation"]["response"] = json!("go ahead");
    fs::write(&authorisation, serde_json::to_vec(&value).unwrap()).ok();
    check(
        "missing explicit print consent is refused".to_owned(),
        docs_authorisation::validate(&authorisation, false).is_err(),
    );
    let calibration = root.join("calibration.json");
    let (_, mut value) = docs_examples::example("calibration").unwrap();
    value["slicer"]["route"] = json!("prusaslicer");
    fs::write(&calibration, serde_json::to_vec(&value).unwrap()).ok();
    check(
        "wrong slicer key is refused".to_owned(),
        docs_other::validate(&calibration, false).is_err(),
    );
    let gcode = root.join("start.gcode");
    fs::write(&gcode, b"PRINT_START BED=60 HOTEND=220 CHAMBER=0\n").ok();
    let parsed = docs_gcode::parse_file(&gcode, 2000);
    check(
        "PRINT_START setpoints parse".to_owned(),
        parsed.is_ok_and(|v| v["ok"] == true && v["bed_c"] == 60 && v["hotend_c"] == 220),
    );
    let _ = fs::remove_dir_all(root);
    json!({"checks":checks,"failed":failed})
}
