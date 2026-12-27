//! Offline lexical inventory checks. The retained capture is historical evidence;
//! constructed macro bodies below are parser cases, never firmware/effect proof.
use serde_json::{Value, json};
use std::path::Path;
use threedp_rs::{deposition::Limits, evidence, lowering::MachineProfile};

fn captured() -> MachineProfile {
    MachineProfile::captured_q2(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/fslicer_deposition/qidi-designed-pins.gcode"),
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &Limits::default(),
    )
    .unwrap()
}

fn lexical_fixture(body: &str) -> MachineProfile {
    let mut machine = captured();
    machine.capture["config"] = json!({
        "gcode_macro PRINT_START": {"gcode": body},
        "gcode_macro PRINT_END": {"gcode": ""},
        "gcode_macro T0": {"gcode": ""},
        "gcode_macro UNLOAD_FILAMENT": {"gcode": ""}
    });
    // The lexical API can inspect these bytes; they do not pass the separate
    // historical machine identity gate or become a qualified machine profile.
    assert_eq!(
        machine.validate(&Limits::default()).unwrap_err().code,
        "machine_mismatch"
    );
    machine
}

fn commands<'a>(inventory: &'a Value, name: &str) -> &'a [Value] {
    inventory["macros"][name]["commands"].as_array().unwrap()
}

fn literal_names<'a>(inventory: &'a Value, name: &str) -> Vec<&'a str> {
    commands(inventory, name)
        .iter()
        .filter(|c| c["dynamic"] == false)
        .map(|c| c["command"].as_str().unwrap())
        .collect()
}

fn missing(inventory: &Value) -> Vec<&str> {
    inventory["missing_implementations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

fn finding(inventory: &Value, code: &str) -> bool {
    inventory["inventory_findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["code"] == code)
}

#[test]
fn exact_capture_inventory_keeps_multiline_spans_and_real_opaque_dependencies() {
    let machine = captured();
    let inventory = machine.macro_evidence();
    assert!(
        inventory["inventory_findings"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{inventory:#}"
    );
    let absent = missing(&inventory);
    for false_dependency in [
        "M83",
        "))",
        "ADAPTED_X_MAX",
        "(ADAPTED_X_MAX,",
        "UNLOAD_T{T}",
    ] {
        assert!(
            !absent.contains(&false_dependency),
            "false dependency {false_dependency}: {absent:?}"
        );
    }
    for opaque in [
        "CUT_FILAMENT",
        "CLEAR_OOZE",
        "CLEAR_FLUSH",
        "EXTRUDER_LOAD",
        "BOX_PRINT_START",
        "BUFFER_MONITORING",
        "DISABLE_BOX_HEATER",
        "SET_PRINT_MAIN_STATUS",
        "SET_PRINT_SUB_STATUS",
        "SAVE_CONFIG_QD",
        "_BED_MESH_CALIBRATE",
    ] {
        assert!(
            absent.contains(&opaque),
            "lost opaque implementation {opaque}: {absent:?}"
        );
    }
    assert_eq!(
        literal_names(&inventory, "BED_MESH_CALIBRATE"),
        vec!["G4", "_BED_MESH_CALIBRATE"]
    );
    assert_eq!(
        literal_names(&inventory, "UNLOAD_FILAMENT"),
        vec![
            "CUT_FILAMENT",
            "MOVE_TO_TRASH",
            "G1",
            "M104",
            "CLEAR_OOZE",
            "CLEAR_FLUSH"
        ]
    );
    let unload = inventory["unresolved_template_calls"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["command"] == "UNLOAD_T{T}")
        .unwrap();
    assert_eq!(unload["source_section"], "gcode_macro UNLOAD_FILAMENT");
    assert_eq!(unload["line_start"], 6);
    assert_eq!(unload["line_end"], 6);
    assert_eq!(unload["classification"], "unresolved_template_call");
    assert_eq!(unload["semantics_resolved"], false);
    // No inferred T substitution is used to manufacture a resolved unload call.
    assert!(inventory["macros"].get("UNLOAD_T0").is_none());

    let m83 = commands(&inventory, "EXTRUSION_AND_FLUSH")
        .iter()
        .find(|c| c["command"] == "M83")
        .unwrap();
    assert_eq!(m83["line_start"], 5);
    assert_eq!(m83["classification"], "known_primitive");
    assert_eq!(m83["semantics_resolved"], false);
    let mesh = &inventory["macros"]["BED_MESH_CALIBRATE"];
    for (first, last) in [(59, 61), (95, 98)] {
        let span = mesh["templates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["line_start"] == first && t["line_end"] == last)
            .unwrap();
        let source: Vec<_> = machine.capture["config"]["gcode_macro BED_MESH_CALIBRATE"]["gcode"]
            .as_str()
            .unwrap()
            .lines()
            .collect();
        assert_eq!(span["text"], source[first - 1..last].join("\n"));
        assert_eq!(span["kind"], "expression");
        assert_eq!(span["evaluated"], false);
    }
    for body in inventory["macros"].as_object().unwrap().values() {
        let section = body["source_section"].as_str().unwrap();
        let source = machine.capture["config"][section]["gcode"]
            .as_str()
            .unwrap();
        assert_eq!(body["gcode"], source);
        assert_eq!(body["sha256"], evidence::digest_bytes(source.as_bytes()));
        assert!(
            body["commands"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["semantics_resolved"] == false)
        );
    }
    assert_eq!(
        inventory["homing_override"],
        machine.capture["config"]["homing_override"]
    );
    assert_eq!(
        inventory["software_version"],
        machine.capture["printer_info"]["software_version"]
    );
}

#[test]
fn nested_quoted_templates_comments_and_surrounding_literals_keep_source_order() {
    let body = r###"G90 ; ignored UNKNOWN_A
# UNKNOWN_B
{% if params.X and (
params.Y or "quoted %}") %}
G1 X{ {'a': [1, 2], 'q': 'brace }'}['a'][0] } ; UNKNOWN_C
{% for i in [1, 2] %}
M83
{action_respond_info(
"literal }} and %} and #; \"quote\"",
)}
{% endfor %}
{% else %} M82 {% endif %} M400 ; UNKNOWN_D
{# comment with {% unmatched
UNKNOWN_E
#} G4 P1
M118 MSG="literal ; # text"
"###;
    let inventory = lexical_fixture(body).macro_evidence();
    assert!(
        inventory["inventory_findings"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{inventory:#}"
    );
    assert_eq!(missing(&inventory), Vec::<&str>::new());
    assert_eq!(
        literal_names(&inventory, "PRINT_START"),
        vec!["G90", "G1", "M83", "M82", "M400", "G4", "M118"]
    );
    let calls = commands(&inventory, "PRINT_START");
    assert_eq!(
        calls
            .iter()
            .map(|c| c["line_start"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 5, 7, 8, 12, 12, 15, 16]
    );
    assert_eq!(calls[3]["line_end"], 10);
    assert_eq!(calls[3]["classification"], "unresolved_template_call");
    assert_eq!(calls[1]["template_arguments"], true);
    assert_eq!(calls[1]["classification"], "known_primitive");
    assert_eq!(calls[7]["text"], "M118 MSG=\"literal ; # text\"");
    assert!(
        calls
            .iter()
            .all(|c| c["source_section"] == "gcode_macro PRINT_START")
    );
}

#[test]
fn transitive_literal_calls_are_case_insensitive_but_template_names_stay_unresolved() {
    let mut machine =
        lexical_fixture("Helper\nUNLOAD_T{T}\nG{# name fragment #}1\n{{ params.CALL }}\n");
    machine.capture["config"]["gcode_macro helper"] =
        json!({"gcode":"M83\nVENDOR_UNKNOWN\nPRINT_START\n"});
    let inventory = machine.macro_evidence();
    assert_eq!(missing(&inventory), vec!["VENDOR_UNKNOWN"]);
    assert_eq!(inventory["macros"].as_object().unwrap().len(), 5);
    assert_eq!(
        commands(&inventory, "PRINT_START")[0]["classification"],
        "captured_macro"
    );
    assert_eq!(
        inventory["unresolved_template_calls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["command"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["UNLOAD_T{T}", "G{# name fragment #}1", "{{ params.CALL }}"]
    );
    assert!(
        inventory["inventory_findings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let unknown = &commands(&inventory, "helper")[1];
    assert_eq!(unknown["source_section"], "gcode_macro helper");
    assert_eq!(unknown["line_start"], 2);
    assert_eq!(unknown["classification"], "missing_implementation");
}

#[test]
fn malformed_and_unsupported_templates_stay_located_without_fake_continuation_calls() {
    for (body, code, literal_after) in [
        (
            "M83\n{action_info(\n\"never closes\nM400",
            "unterminated_template",
            false,
        ),
        (
            "M83\n{% include \"macros.cfg\" %}\nVENDOR_NEW",
            "unsupported_template",
            true,
        ),
        ("M83\n{% if x %}\nVENDOR_NEW", "unterminated_template", true),
        ("M83\n{% endif %}\nVENDOR_NEW", "unsupported_template", true),
        ("M83\n{(]}\nVENDOR_NEW", "unsupported_template", false),
        (
            "M83\n{# never closed\nVENDOR_NEW",
            "unterminated_template",
            false,
        ),
    ] {
        let inventory = lexical_fixture(body).macro_evidence();
        assert!(finding(&inventory, code), "{body}: {inventory:#}");
        assert_eq!(missing(&inventory).contains(&"VENDOR_NEW"), literal_after);
        assert!(!missing(&inventory).contains(&"M83"));
        assert!(!missing(&inventory).contains(&"M400"));
        assert!(
            inventory["inventory_findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["source_section"] == "gcode_macro PRINT_START" && f["line_start"] == 2)
        );
        assert_eq!(commands(&inventory, "PRINT_START")[0]["command"], "M83");
    }
    let inventory = lexical_fixture("M118 MSG=\"unterminated").macro_evidence();
    assert!(finding(&inventory, "unterminated_literal_quote"));
}

#[test]
fn inventory_byte_record_depth_and_transitive_limits_report_truncation() {
    let too_large = " ".repeat(1024 * 1024 + 1);
    let too_many_records = "M83\n".repeat(16_385);
    let too_deep = format!("{{{}0{}}}", "(".repeat(65), ")".repeat(65));
    for body in [&too_large, &too_many_records, &too_deep] {
        let inventory = lexical_fixture(body).macro_evidence();
        assert!(finding(&inventory, "inventory_budget_exceeded"));
        assert!(missing(&inventory).is_empty());
        assert!(
            inventory["macros"]
                .as_object()
                .unwrap()
                .values()
                .map(|v| v["commands"].as_array().unwrap().len()
                    + v["templates"].as_array().unwrap().len())
                .sum::<usize>()
                <= 16_384
        );
    }
    let mut machine = lexical_fixture("CHAIN_0");
    for i in 0..260 {
        machine.capture["config"][format!("gcode_macro CHAIN_{i}")] =
            json!({"gcode":format!("CHAIN_{}", i + 1)});
    }
    let inventory = machine.macro_evidence();
    assert!(finding(&inventory, "inventory_budget_exceeded"));
    assert_eq!(inventory["macros"].as_object().unwrap().len(), 256);
    assert!(missing(&inventory).is_empty());
}
