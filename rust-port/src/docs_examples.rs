//! Native, embedded examples for each public 3dp document schema.
//!
//! The files are fixed snapshots of the contract examples. Conformance tests
//! compare them with the Python reference while the port is in progress.

use serde_json::Value;

pub const SCHEMAS: [&str; 8] = [
    "3dp/brief/1",
    "3dp/cad-part/1",
    "3dp/slice-bundle/1",
    "3dp/print-authorisation/1",
    "3dp/machine-command/1",
    "3dp/measurement/1",
    "3dp/calibration/1",
    "3dp/iteration/1",
];

/// Some contracts bind another example's exact bytes. Preserve them when
/// staging the linked documents for offline validation.
pub(crate) fn source(name: &str) -> Option<(&'static str, &'static str)> {
    let schema = if name.starts_with("3dp/") {
        name.to_owned()
    } else {
        format!("3dp/{name}/1")
    };
    let source = match schema.as_str() {
        "3dp/brief/1" => include_str!("../assets/doc_examples/brief.json"),
        "3dp/cad-part/1" => include_str!("../assets/doc_examples/cad-part.json"),
        "3dp/slice-bundle/1" => include_str!("../assets/doc_examples/slice-bundle.json"),
        "3dp/print-authorisation/1" => {
            include_str!("../assets/doc_examples/print-authorisation.json")
        }
        "3dp/machine-command/1" => include_str!("../assets/doc_examples/machine-command.json"),
        "3dp/measurement/1" => include_str!("../assets/doc_examples/measurement.json"),
        "3dp/calibration/1" => include_str!("../assets/doc_examples/calibration.json"),
        "3dp/iteration/1" => include_str!("../assets/doc_examples/iteration.json"),
        _ => return None,
    };
    let schema = SCHEMAS.iter().copied().find(|item| *item == schema)?;
    Some((schema, source))
}

pub fn example(name: &str) -> Option<(&'static str, Value)> {
    let (schema, source) = source(name)?;
    Some((
        schema,
        serde_json::from_str(source).expect("embedded document example is JSON"),
    ))
}
