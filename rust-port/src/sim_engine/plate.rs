//! Replayed whole-plate package through both physical inputs. A matching model
//! is integration evidence; only the final reports can establish eligibility.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde_json::{Value, json};

use super::{
    direct::{self, DirectOptions, PreparedEvents},
    process::Kind,
    run::{self, SimOptions},
};
use crate::{deposition as d, native_slice as n};

pub struct PlatePrediction {
    pub package: Value,
    pub direct: run::SimResult,
    pub emitted: run::SimResult,
    pub reconciliation: Value,
}

fn failure(code: &str, message: impl Into<String>, exit_code: i32) -> n::NativeFailure {
    n::NativeFailure {
        code: code.into(),
        message: message.into(),
        exit_code,
        hint: "Keep the package and both physical reports for the exact failed input.".into(),
        attempt: None,
    }
}
fn physics(error: crate::simulation::SimFailure) -> n::NativeFailure {
    failure(error.code, error.message, error.exit_code)
}

/// Replay must hold the source resolver while *both* routes perform their own
/// source validation. An ineligible native package can still be diagnosed; its
/// package gate is retained in the combined eligibility result.
pub fn predict_package(
    directory: &Path,
    package_sha256: &str,
    options: &SimOptions,
    input: &DirectOptions,
    resources: &n::ReaderResources,
) -> n::Result<PlatePrediction> {
    let (package, direct_input, emitted_input, attribution) = n::with_replayed_package(
        directory,
        package_sha256,
        &input.limits,
        resources,
        |reopened| {
            let Some(binding) = reopened.inspection.plate.as_ref() else {
                return Err(failure(
                    "not_plate_package",
                    "Expected a native whole-plate package.",
                    2,
                ));
            };
            let direct_input =
                direct::prepare_execution(&reopened.execution, input).map_err(physics)?;
            let (direct_summary, direct_covered) =
                check_attribution(&reopened.execution, binding, &direct_input, "direct")?;
            let emitted_input =
                direct::prepare_emitted(&reopened.execution, &reopened.output, input)
                    .map_err(physics)?;
            let (emitted_summary, emitted_covered) =
                check_attribution(&reopened.execution, binding, &emitted_input, "emitted")?;
            if direct_covered != emitted_covered {
                return Err(failure(
                    "plate_attribution_mismatch",
                    "Direct and audited emitted inputs cover different source events or native purposes.",
                    5,
                ));
            }
            let attribution = json!({"routes":[direct_summary,emitted_summary],
                "source_events":direct_covered.len(),
                "scope":"Exact plate instance, material, layer, stratum and native-purpose identity on deposited input spans."});
            let package = serde_json::to_value(&reopened.inspection)
                .map_err(|e| failure("invalid_package", e.to_string(), 4))?;
            Ok((package, direct_input, emitted_input, attribution))
        },
    )?;
    // The archive resolver admits only original plate sources. Simulator models,
    // calibrations and physical-profile evidence retain their own real artifact
    // identities and must be opened after that source-only scope ends.
    let direct = run::run_prepared(&direct_input, options).map_err(physics)?;
    drop(direct_input);
    // Bind the evaluated actuator stream to the archived final file before
    // and after Engine runs, not merely to an in-memory copy.
    let emitted = run::run_prepared_file(
        &emitted_input,
        &directory.join("native.gcode"),
        options,
        input.limits.max_input_bytes,
    )
    .map_err(physics)?;
    drop(emitted_input);
    let reconciliation = reconcile(&package, &attribution, &direct, &emitted);
    Ok(PlatePrediction {
        package,
        direct,
        emitted,
        reconciliation,
    })
}

fn has_3d_motion(a: [f64; 3], b: [f64; 3]) -> bool {
    (b[0] - a[0]).hypot(b[1] - a[1]).hypot(b[2] - a[2]) > 0.
}

fn is_deposition_move(
    kind: Kind,
    extrusion_mm: f64,
    start: Option<[f64; 3]>,
    end: Option<[f64; 3]>,
) -> bool {
    kind == Kind::Extrude
        && extrusion_mm > 0.
        && start.zip(end).is_some_and(|(a, b)| has_3d_motion(a, b))
}

/// Every native deposited span must retain the exact calling event's plate
/// ownership, source layer, local stratum and material through text reimport.
/// Prime/park commands without a plate object do not acquire one here.
type Coverage = BTreeSet<(String, usize, String, Option<String>, Option<String>)>;

fn check_attribution(
    plan: &crate::lowering::ExecutionPlan,
    binding: &n::PlatePackageBinding,
    prepared: &PreparedEvents,
    name: &str,
) -> n::Result<(Value, Coverage)> {
    let d::ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(failure(
            "not_native_plate",
            "Execution has no native plate intent.",
            5,
        ));
    };
    let plate = intent.plate_bindings.as_ref().ok_or_else(|| {
        failure(
            "missing_plate_bindings",
            "Native intent has no instance ownership map.",
            5,
        )
    })?;
    let events = plan
        .events
        .iter()
        .enumerate()
        .map(|(index, event)| (event.id.as_str(), (index, event)))
        .collect::<BTreeMap<_, _>>();
    let expected = plan
        .events
        .iter()
        .zip(&plan.origins)
        .filter(|(event, origin)| {
            origin.phase == crate::lowering::Phase::Deposition
                && event
                    .object_id
                    .as_ref()
                    .is_some_and(|id| plate.objects.contains_key(id))
                && event.spans.iter().any(|span| {
                    span.volumes.deposited_command_mm3.unwrap_or(0.) > 0.
                        && has_3d_motion(span.start.0, span.end.0)
                })
        })
        .map(|(event, _)| event.id.clone())
        .collect::<BTreeSet<_>>();
    let mut counts = binding
        .targets
        .keys()
        .map(|id| (id.clone(), 0usize))
        .collect::<BTreeMap<_, _>>();
    let mut covered = BTreeSet::new();
    for row in prepared.moves().iter().filter(|row| {
        is_deposition_move(
            row.process.kind,
            row.process.extrusion_mm,
            row.process.start,
            row.process.end,
        )
    }) {
        let origin = &row.origin;
        let Some(object) = origin.object_id.as_deref() else {
            if expected.contains(&origin.layer_source_event_id) {
                return Err(failure(
                    "plate_attribution",
                    format!(
                        "{name}: {} lost its plate object",
                        origin.layer_source_event_id
                    ),
                    5,
                ));
            }
            continue;
        };
        let local = plate.objects.get(object).ok_or_else(|| {
            failure(
                "unbound_deposition",
                format!("{name}: {object} has no plate instance binding"),
                5,
            )
        })?;
        let count = counts.get_mut(&local.instance).ok_or_else(|| {
            failure(
                "unknown_instance",
                format!("{name}: {} is outside the archived plate", local.instance),
                5,
            )
        })?;
        let (source_index, source) = events
            .get(origin.layer_source_event_id.as_str())
            .ok_or_else(|| {
                failure(
                    "missing_source_event",
                    format!("{name}: {}", origin.layer_source_event_id),
                    5,
                )
            })?;
        if source.object_id.as_deref() != Some(object)
            || source.material_id.as_ref() != origin.material_id.as_ref()
            || source.layer != origin.layer
            || source.stratum.as_ref() != origin.stratum.as_ref()
            || crate::lowering::native_purpose(plan, &plan.origins[*source_index])
                != origin.native_purpose.as_ref()
            || origin.stratum.as_ref().is_none_or(|s| {
                row.process
                    .height_mm
                    .is_none_or(|h| (h - s.height_mm).abs() > 1.1e-6)
            })
        {
            return Err(failure(
                "plate_attribution",
                format!(
                    "{name}: deposited event {} lost its object/material/explicit stratum",
                    source.id
                ),
                5,
            ));
        }
        *count += 1;
        let purpose = origin
            .native_purpose
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| failure("invalid_purpose", e.to_string(), 4))?;
        covered.insert((
            source.id.clone(),
            origin.layer,
            object.to_owned(),
            origin.material_id.clone(),
            purpose,
        ));
    }
    if counts.values().any(|count| *count == 0) {
        return Err(failure(
            "missing_instance_prediction",
            format!("{name}: at least one archived plate instance has no deposited move"),
            5,
        ));
    }
    let actual = covered
        .iter()
        .map(|(id, ..)| id.clone())
        .collect::<BTreeSet<_>>();
    if actual != expected {
        return Err(failure(
            "plate_event_coverage",
            format!("{name}: deposited native source events differ from the complete plate plan"),
            5,
        ));
    }
    Ok((
        json!({"route":name,"deposited_spans_by_instance":counts}),
        covered,
    ))
}

const COORD_MM: f64 = 1.1e-6;
const VOLUME_MM3: f64 = 1e-6;
const TIME_S: f64 = 1e-5;
const FIELD_ABS: f64 = 1e-5;

fn compare_values(a: &[f64], b: &[f64], limit: f64, name: &str, issues: &mut Vec<Value>) {
    if a.len() != b.len() {
        issues.push(
            json!({"field":name,"code":"length_mismatch","direct":a.len(),"emitted":b.len()}),
        );
        return;
    }
    if let Some((index, (&left, &right))) =
        a.iter().zip(b).enumerate().find(|(_, (left, right))| {
            !left.is_finite() || !right.is_finite() || (**left - **right).abs() > limit
        })
    {
        issues.push(
            json!({"field":name,"code":"outside_tolerance","index":index,
            "direct":left,"emitted":right,"limit":limit}),
        );
    }
}

fn compare_report_volumes(direct: &Value, emitted: &Value) -> (Vec<Value>, Vec<&'static str>) {
    let mut issues = Vec::new();
    let mut unknown_fields = Vec::new();
    let direct_mode = direct.get("numerical_mode");
    let emitted_mode = emitted.get("numerical_mode");
    let same_mode = direct_mode
        .zip(emitted_mode)
        .is_some_and(|(a, b)| a == b && a["dynamics"].is_boolean());
    if !same_mode {
        issues.push(json!({"code":"numerical_mode_mismatch",
            "direct":direct_mode,"emitted":emitted_mode}));
    }
    let both_static = same_mode && direct["numerical_mode"]["dynamics"] == false;
    for name in [
        "desired_known_mm3",
        "commanded_signed_known_mm3",
        "deposited_command_known_mm3",
        "simulated_delivered_mm3",
    ] {
        let left = direct["volume_accounting"].get(name);
        let right = emitted["volume_accounting"].get(name);
        if left.is_none() || right.is_none() {
            issues.push(json!({"field":name,"code":"volume_missing",
                "direct":left,"emitted":right}));
            continue;
        }
        // Only the explicitly unknown physical delivery is comparable by scope:
        // both routes must have run with dynamics disabled in the same mode.
        if name == "simulated_delivered_mm3"
            && both_static
            && matches!((left, right), (Some(Value::Null), Some(Value::Null)))
        {
            unknown_fields.push(name);
            continue;
        }
        if !left
            .and_then(Value::as_f64)
            .zip(right.and_then(Value::as_f64))
            .is_some_and(|(a, b)| a.is_finite() && b.is_finite() && (a - b).abs() <= VOLUME_MM3)
        {
            issues.push(json!({"field":name,"code":"volume_mismatch",
                "direct":left,"emitted":right}));
        }
    }
    (issues, unknown_fields)
}

fn reconcile(
    package: &Value,
    attribution: &Value,
    direct: &run::SimResult,
    emitted: &run::SimResult,
) -> Value {
    let mut issues = Vec::new();
    let a = &direct.view;
    let b = &emitted.view;
    if a.is_empty()
        || b.is_empty()
        || a.len() != b.len()
        || a.cls != b.cls
        || a.outer != b.outer
        || a.tool != b.tool
        || a.object_id != b.object_id
        || a.object_names != b.object_names
    {
        issues.push(json!({"code":"element_identity_mismatch",
            "direct":a.len(),"emitted":b.len()}));
    }
    for (name, left, right, limit) in [
        ("x0", &a.x0, &b.x0, COORD_MM),
        ("y0", &a.y0, &b.y0, COORD_MM),
        ("x1", &a.x1, &b.x1, COORD_MM),
        ("y1", &a.y1, &b.y1, COORD_MM),
        ("z", &a.z, &b.z, COORD_MM),
        ("height", &a.height, &b.height, COORD_MM),
        ("width", &a.width, &b.width, FIELD_ABS),
        ("area", &a.area, &b.area, FIELD_ABS),
        ("time", &a.t, &b.t, TIME_S),
        ("substrate", &a.substrate_c, &b.substrate_c, FIELD_ABS),
        ("weld", &a.weld, &b.weld, FIELD_ABS),
        ("support", &a.support, &b.support, FIELD_ABS),
        ("sag", &a.sag, &b.sag, FIELD_ABS),
        ("flow_ratio", &a.flow_ratio, &b.flow_ratio, FIELD_ABS),
    ] {
        compare_values(left, right, limit, name, &mut issues);
    }
    if direct.report["model_input_sha256"] != emitted.report["model_input_sha256"] {
        issues.push(json!({"code":"model_input_mismatch"}));
    }
    let (volume_issues, unknown_fields) = compare_report_volumes(&direct.report, &emitted.report);
    issues.extend(volume_issues);
    let ta = &direct.report["timing"];
    let tb = &emitted.report["timing"];
    if ta["known_time_s"]
        .as_f64()
        .zip(tb["known_time_s"].as_f64())
        .is_none_or(|(l, r)| (l - r).abs() > TIME_S)
    {
        issues.push(json!({"code":"known_time_mismatch"}));
    }
    if ta["complete"] != tb["complete"]
        || ta["total_time_s"].is_null() != tb["total_time_s"].is_null()
    {
        issues.push(json!({"code":"timing_scope_mismatch"}));
    }
    if ta["complete"] == true {
        if ta["total_time_s"]
            .as_f64()
            .zip(tb["total_time_s"].as_f64())
            .is_none_or(|(l, r)| (l - r).abs() > TIME_S)
        {
            issues.push(json!({"code":"total_time_mismatch"}));
        }
    }
    let matches = issues.is_empty();
    let eligible = matches
        && unknown_fields.is_empty()
        && package["selection_eligible"] == true
        && direct.report["optimizer_eligibility"]["eligible"] == true
        && emitted.report["optimizer_eligibility"]["eligible"] == true;
    json!({"schema":"3dp/native-plate-physics/1","package_sha256":package["package_sha256"],
        "gcode_sha256":package["gcode_sha256"],"attribution":attribution,
        "matches":matches,"issues":issues,"unknown_fields":unknown_fields,
        "optimizer_eligible":eligible,
        "timing":{"complete":ta["complete"] == true && tb["complete"] == true,
            "total_time_s":if ta["complete"] == true && tb["complete"] == true
                && matches {ta["total_time_s"].clone()} else {Value::Null},
            "direct_known_time_s":ta["known_time_s"],"emitted_known_time_s":tb["known_time_s"]},
        "tolerances":{"coordinate_mm":COORD_MM,"volume_mm3":VOLUME_MM3,
            "time_s":TIME_S,"field_absolute":FIELD_ABS},
        "scope":"Same physical model on exact native ordered events and independently audited final G-code. Agreement is integration evidence, not measured accuracy or print authorization."})
}

#[cfg(test)]
mod tests {
    use super::{Kind, VOLUME_MM3, compare_report_volumes, is_deposition_move, reconcile, run};
    use crate::simulation::SimView;
    use serde_json::{Value, json};

    fn volume_report(dynamics: bool, delivered: Value) -> Value {
        json!({"numerical_mode":{"thermal":"lumped","dynamics":dynamics,
                "element_mm":0.5,"raster_mm":0.1},
            "volume_accounting":{"desired_known_mm3":76.66979305299436,
                "commanded_signed_known_mm3":75.13639719193442,
                "deposited_command_known_mm3":75.13639719193442,
                "simulated_delivered_mm3":delivered}})
    }

    fn issue(issues: &[Value], code: &str, field: Option<&str>) -> bool {
        issues
            .iter()
            .any(|row| row["code"] == code && field.is_none_or(|field| row["field"] == field))
    }

    #[test]
    fn delivered_unknown_requires_two_explicit_static_nulls_and_never_qualifies_volume() {
        let direct = volume_report(false, Value::Null);
        let emitted = volume_report(false, Value::Null);
        let (issues, unknown_fields) = compare_report_volumes(&direct, &emitted);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(unknown_fields, ["simulated_delivered_mm3"]);
        assert!(!unknown_fields.is_empty()); // Reconciliation excludes unknowns from eligibility.

        let mut missing = emitted.clone();
        missing["volume_accounting"]
            .as_object_mut()
            .unwrap()
            .remove("simulated_delivered_mm3");
        let (issues, unknown_fields) = compare_report_volumes(&direct, &missing);
        assert!(issue(
            &issues,
            "volume_missing",
            Some("simulated_delivered_mm3")
        ));
        assert!(unknown_fields.is_empty());

        let unequal_scope = volume_report(false, json!(75.));
        let (issues, unknown_fields) = compare_report_volumes(&direct, &unequal_scope);
        assert!(issue(
            &issues,
            "volume_mismatch",
            Some("simulated_delivered_mm3")
        ));
        assert!(unknown_fields.is_empty());

        let dynamic = volume_report(true, Value::Null);
        let (issues, unknown_fields) = compare_report_volumes(&dynamic, &dynamic);
        assert!(issue(
            &issues,
            "volume_mismatch",
            Some("simulated_delivered_mm3")
        ));
        assert!(unknown_fields.is_empty());

        let (issues, unknown_fields) = compare_report_volumes(&direct, &dynamic);
        assert!(issue(&issues, "numerical_mode_mismatch", None));
        assert!(issue(
            &issues,
            "volume_mismatch",
            Some("simulated_delivered_mm3")
        ));
        assert!(unknown_fields.is_empty());

        let mut known_null = direct.clone();
        known_null["volume_accounting"]["desired_known_mm3"] = Value::Null;
        let (issues, _) = compare_report_volumes(&known_null, &known_null);
        assert!(issue(&issues, "volume_mismatch", Some("desired_known_mm3")));
    }

    #[test]
    fn finite_delivery_retains_original_tolerance_and_requires_same_physics_mode() {
        let direct = volume_report(true, json!(75.));
        let close = volume_report(true, json!(75. + VOLUME_MM3 / 2.));
        let (issues, unknown_fields) = compare_report_volumes(&direct, &close);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(unknown_fields.is_empty());

        let far = volume_report(true, json!(75. + 2. * VOLUME_MM3));
        let (issues, _) = compare_report_volumes(&direct, &far);
        assert!(issue(
            &issues,
            "volume_mismatch",
            Some("simulated_delivered_mm3")
        ));

        let other_mode = volume_report(false, json!(75.));
        let (issues, _) = compare_report_volumes(&direct, &other_mode);
        assert!(issue(&issues, "numerical_mode_mismatch", None));
    }

    #[test]
    fn agreed_unknown_delivery_matches_but_cannot_promote_an_otherwise_eligible_plate() {
        let view = SimView {
            x0: vec![0.],
            y0: vec![0.],
            x1: vec![1.],
            y1: vec![0.],
            z: vec![0.2],
            height: vec![0.2],
            width: vec![0.4],
            area: vec![0.08],
            t: vec![1.],
            substrate_c: vec![50.],
            weld: vec![1.],
            support: vec![0.],
            sag: vec![0.],
            flow_ratio: vec![1.],
            cls: vec![0],
            outer: vec![1],
            tool: vec![0],
            object_id: vec![1],
            object_names: vec!["small".into()],
            ..SimView::default()
        };
        let mut report = volume_report(false, Value::Null);
        report["model_input_sha256"] = json!("same-model");
        report["timing"] = json!({"known_time_s":1.,"complete":false,"total_time_s":null});
        report["optimizer_eligibility"] = json!({"eligible":true});
        let direct = run::SimResult {
            view: view.clone(),
            report: report.clone(),
        };
        let emitted = run::SimResult { view, report };
        let result = reconcile(
            &json!({"selection_eligible":true}),
            &json!({}),
            &direct,
            &emitted,
        );
        assert_eq!(result["matches"], true);
        assert_eq!(result["issues"], json!([]));
        assert_eq!(result["unknown_fields"], json!(["simulated_delivered_mm3"]));
        assert_eq!(result["optimizer_eligible"], false);
    }

    #[test]
    fn vertical_and_tapered_deposition_count_but_e_only_recover_does_not() {
        let at = Some([1., 2., 0.2]);
        assert!(!is_deposition_move(Kind::Extruder, 0.4, at, at));
        assert!(!is_deposition_move(
            Kind::Extruder,
            0.4,
            at,
            Some([1., 2., 0.4])
        ));
        assert!(!is_deposition_move(
            Kind::Extrude,
            0.,
            at,
            Some([2., 2., 0.2])
        ));
        assert!(is_deposition_move(
            Kind::Extrude,
            0.4,
            at,
            Some([1., 2., 0.4])
        ));
        assert!(is_deposition_move(
            Kind::Extrude,
            0.4,
            at,
            Some([2., 2., 0.4])
        ));
        assert!(is_deposition_move(
            Kind::Extrude,
            0.4,
            at,
            Some([2., 2., 0.2])
        ));
        assert!(!is_deposition_move(
            Kind::Travel,
            0.4,
            at,
            Some([2., 2., 0.2])
        ));
    }
}
