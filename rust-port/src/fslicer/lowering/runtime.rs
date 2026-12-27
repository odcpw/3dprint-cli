//! Historical inputs to captured macros, not assertions about a live printer.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimePredicate {
    ExactValue,
    NonemptyObject,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeAssumption {
    /// JSON pointer in the original full recorder snapshot.
    pub pointer: String,
    pub captured_value: Value,
    pub snapshot_sha256: String,
    pub predicate: RuntimePredicate,
    pub dispatch_requirement: String,
}

pub(super) fn assumptions(m: &MachineProfile) -> Vec<RuntimeAssumption> {
    let mut inputs = Vec::new();
    for key in [
        "enable_box",
        "box_count",
        "enable_polar_cooler",
        "z_offset",
        "value_t0",
        "beep",
    ] {
        inputs.push((
            format!("/status/save_variables/variables/{key}"),
            m.capture["variables"][key].clone(),
            RuntimePredicate::ExactValue,
        ));
    }
    inputs.push((
        "/status/gcode_macro G29/k".into(),
        m.capture["runtime_status"]["gcode_macro G29"]["k"].clone(),
        RuntimePredicate::ExactValue,
    ));
    for key in [
        "mesh_margin",
        "fuzz_amount",
        "probe_dock_enable",
        "verbose_enable",
        "attach_macro",
        "detach_macro",
    ] {
        inputs.push((
            format!("/status/gcode_macro _KAMP_Settings/{key}"),
            m.capture["runtime_status"]["gcode_macro _KAMP_Settings"][key].clone(),
            RuntimePredicate::ExactValue,
        ));
    }
    inputs.push((
        "/status/box_extras".into(),
        m.capture["runtime_status"]["box_extras"].clone(),
        RuntimePredicate::NonemptyObject,
    ));
    inputs.into_iter().map(|(pointer, captured_value, predicate)| RuntimeAssumption {
        pointer, captured_value, predicate, snapshot_sha256: m.snapshot_sha256.clone(),
        dispatch_requirement: "Must be re-verified live before dispatch; captured values are offline assumptions, not current printer state or complete firmware input closure.".into(),
    }).collect()
}
