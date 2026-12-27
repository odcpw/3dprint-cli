//! Measured print fit analysis; proposals never write calibration settings.

use crate::docs_input;
use crate::docs_other;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub mod history;

const SPREAD_LIMIT_MM: f64 = 0.08;
const SCALE_FLOOR_MM: f64 = 0.05;

#[derive(Debug)]
pub struct QaFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
fn refuse(code: &'static str, message: impl Into<String>, exit_code: i32) -> QaFailure {
    QaFailure {
        code,
        message: message.into(),
        exit_code,
    }
}
fn round(value: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (value * m).round_ties_even() / m
}
fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

fn feature_rows(data: &Value) -> Vec<Value> {
    data["features"].as_array().unwrap().iter().map(|feature|{
        let readings:Vec<f64>=feature["measured_mm"].as_array().unwrap().iter().map(|v|v.as_f64().unwrap()).collect();
        let mut ordered=readings.clone();let med=median(&mut ordered);
        let spread=ordered.last().unwrap()-ordered.first().unwrap();let nominal=feature["nominal_mm"].as_f64().unwrap();
        json!({"id":feature["id"],"kind":feature["kind"],"axis":feature["axis"],"nominal_mm":nominal,"readings":readings,"median_mm":round(med,4),"spread_mm":round(spread,4),"error_mm":round(med-nominal,4),"z_mm":feature.get("z_mm"),"confidence":feature["confidence"],"flagged_spread":spread>SPREAD_LIMIT_MM&&feature["confidence"]=="measured"})
    }).collect()
}

fn axis_fits(rows: &[Value]) -> Vec<Value> {
    let mut grouped: BTreeMap<String, BTreeMap<String, Vec<f64>>> = BTreeMap::new();
    for row in rows {
        if row["confidence"] != "measured"
            || row["kind"] != "outer"
            || !matches!(row["axis"].as_str(), Some("X" | "Y" | "Z"))
        {
            continue;
        }
        grouped
            .entry(row["axis"].as_str().unwrap().to_owned())
            .or_default()
            .entry(row["nominal_mm"].to_string())
            .or_default()
            .push(row["median_mm"].as_f64().unwrap());
    }
    let mut fits = Vec::new();
    for (axis, by_nominal) in grouped {
        let mut points: Vec<_> = by_nominal
            .into_iter()
            .map(|(nominal, mut values)| (nominal.parse::<f64>().unwrap(), median(&mut values)))
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        let nominals: Vec<_> = points.iter().map(|p| p.0).collect();
        if points.len() == 1 {
            let (nominal, measured) = points[0];
            let offset = round(measured - nominal, 4);
            fits.push(json!({"axis":axis,"nominals_mm":nominals,"scale":null,"offset_mm":offset,"per_side_offset_mm":round((measured-nominal)/2.0,4),"scale_refused":"one nominal on this axis cannot separate scale from offset; the offset shown assumes s = 1. Print a second size on this axis (private background reference not included)"}));
        } else {
            let (small_nominal, small) = points[0];
            let (large_nominal, large) = points[points.len() - 1];
            let scale = (large - small) / (large_nominal - small_nominal);
            let offset = small - scale * small_nominal;
            let span = large_nominal;
            let negligible = (scale - 1.0).abs() * span < SCALE_FLOOR_MM;
            let note = if negligible {
                format!(
                    "|s-1| over {span} mm is under {SCALE_FLOOR_MM} mm: set s = 1 and put everything in the offset"
                )
            } else {
                "the scale term is larger than a measurement; keep it".to_owned()
            };
            fits.push(json!({"axis":axis,"nominals_mm":nominals,"scale":round(scale,6),"scale_percent":round(scale*100.0,4),"offset_mm":round(offset,4),"per_side_offset_mm":round(offset/2.0,4),"scale_negligible":negligible,"scale_note":note}));
        }
    }
    fits
}

fn holes(rows: &[Value]) -> Value {
    let mut holes: Vec<_> = rows
        .iter()
        .filter(|row| row["kind"] == "hole" && row["confidence"] == "measured")
        .collect();
    if holes.is_empty() {
        return Value::Null;
    }
    holes.sort_by(|a, b| {
        a["nominal_mm"]
            .as_f64()
            .unwrap()
            .total_cmp(&b["nominal_mm"].as_f64().unwrap())
    });
    let per_side:Vec<_>=holes.iter().map(|row|{let nominal=row["nominal_mm"].as_f64().unwrap();let measured=row["median_mm"].as_f64().unwrap();json!({"id":row["id"],"nominal_mm":nominal,"median_mm":measured,"per_side_error_mm":round((nominal-measured)/2.0,4)})}).collect();
    let diameters: BTreeSet<_> = holes.iter().map(|r| r["nominal_mm"].to_string()).collect();
    if diameters.len() < 2 {
        return json!({"holes":per_side,"character":null,"refused":"one hole diameter cannot separate a per-side offset from a proportional chord effect; measure a second diameter (private background reference not included)"});
    }
    let mut values: Vec<_> = per_side
        .iter()
        .map(|r| r["per_side_error_mm"].as_f64().unwrap())
        .collect();
    let drift = values.iter().copied().reduce(f64::max).unwrap()
        - values.iter().copied().reduce(f64::min).unwrap();
    let constant = drift <= 0.02;
    let offset = if constant {
        json!(round(median(&mut values), 4))
    } else {
        Value::Null
    };
    json!({"holes":per_side,"character":if constant {"constant_per_side_offset"} else {"proportional"},"per_side_offset_mm":offset,"drift_mm":round(drift,4),"note":if constant {"per-side error agrees across diameters to within 0.02 mm, so it is a constant offset and belongs in the hole knob"} else {"per-side error grows with diameter, so it is scale and belongs in the shrink value, not in the hole knob (private background reference not included)"}})
}

fn elephant_foot(rows: &[Value]) -> Value {
    for row in rows {
        if row["confidence"] != "measured"
            || row["kind"] != "outer"
            || row["z_mm"].as_f64().is_none_or(|z| z > 0.5)
        {
            continue;
        }
        for other in rows {
            if std::ptr::eq(row, other)
                || other["confidence"] != "measured"
                || other["kind"] != "outer"
                || other["z_mm"].as_f64().is_none_or(|z| z <= 0.5)
                || other["axis"] != row["axis"]
                || other["nominal_mm"] != row["nominal_mm"]
            {
                continue;
            }
            let flare = row["median_mm"].as_f64().unwrap() - other["median_mm"].as_f64().unwrap();
            return json!({"source":[row["id"],other["id"]],"flare_mm":round(flare,4),"per_side_mm":round(flare/2.0,4),"z_offset_fault":flare/2.0>0.3});
        }
    }
    for row in rows {
        if row["confidence"] != "derived"
            || row["kind"] != "derived"
            || !row["id"].as_str().unwrap().contains("foot")
        {
            continue;
        }
        if let Some(base) = rows.iter().find(|other| {
            other["confidence"] == "measured"
                && other["kind"] == "outer"
                && other["axis"] == row["axis"]
                && other["nominal_mm"] == row["nominal_mm"]
        }) {
            let flare = row["median_mm"].as_f64().unwrap() - base["median_mm"].as_f64().unwrap();
            return json!({"source":[row["id"],base["id"]],"flare_mm":round(flare,4),"per_side_mm":round(flare/2.0,4),"z_offset_fault":flare/2.0>0.3});
        }
    }
    Value::Null
}

fn portability(document: &Value) -> Value {
    let mut refs = Vec::new();
    let mut relative = Vec::new();
    for (pointer, value) in [
        ("$.part.cad_part", &document["part"]["cad_part"]),
        ("$.print.authorisation", &document["print"]["authorisation"]),
        ("$.readback", &document["readback"]),
    ] {
        if let Some(path) = value["path"].as_str() {
            let absolute = Path::new(path).is_absolute();
            refs.push(json!({"pointer":pointer,"path":path,"absolute":absolute}));
            if !absolute {
                relative.push(pointer);
            }
        }
    }
    let note = if relative.is_empty() {
        "every nested artifact ref is absolute, so this document still resolves when it is cited as physical_evidence and packaged".to_owned()
    } else {
        format!(
            "nested artifact refs are relative: {}. They resolve against this document's directory in validate_doc and against the process cwd in the packager, so citing this measurement as physical_evidence can fail `3dp package` with missing_artifact. Rewrite them as absolute paths before it is cited",
            relative.join(", ")
        )
    };
    json!({"refs":refs,"relative_refs":relative,"portable":relative.is_empty(),"note":note})
}

fn proposals(
    route: &str,
    fits: &[Value],
    holes: &Value,
    foot: &Value,
    unmet: &[Value],
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut contour = fits
        .iter()
        .find(|f| matches!(f["axis"].as_str(), Some("X" | "Y")));
    if contour.is_some_and(|fit| {
        fit["scale"].is_null() || unmet.iter().any(|g| g == "two_nominals_per_axis")
    }) {
        out.push(json!({"key":null,"value":null,"why":"UNMET two_nominals_per_axis: one nominal on this axis cannot separate scale from offset, so the offset shown assumes s = 1 and no contour or shrink key is named. Print the 100 mm bar (bar_x or bar_y on the coupon plate) alongside the 20 mm cube, measure it on the same axis, and run this again."}));
        contour = None;
    }
    if let Some(fit) = contour {
        let per_side = fit["per_side_offset_mm"].as_f64().unwrap();
        if route == "prusaslicer" {
            out.push(json!({"key":"xy_size_compensation","value":round(-per_side,2),"why":"negative moves every contour inwards; it enlarges holes by the same amount, so on this route the outside and the holes cannot be corrected separately"}));
        } else {
            out.push(json!({"key":"xy_contour_compensation","value":round(-per_side,2),"why":"positive makes contours bigger, so the correction is the negated per-side offset"}));
        }
        if let Some(scale) = fit["scale"].as_f64()
            && fit["scale_negligible"] != true
        {
            if route == "prusaslicer" {
                out.push(json!({"key":"filament_shrinkage_compensation_xy","value":round((1.0-scale)*100.0,3),"why":"PrusaSlicer takes percent shrink: 1 % when 99 mm was measured for 100"}));
            } else {
                out.push(json!({"key":"filament_shrink","value":format!("{:.2}%",scale*100.0),"why":"Orca and QIDI Studio take measured/nominal: 100.2 % when 100.2 mm was measured for 100. It is not PrusaSlicer's number with the sign flipped"}));
            }
        }
    }
    if holes.is_object() && holes["per_side_offset_mm"].as_f64().is_some() {
        if unmet.iter().any(|g| g == "two_hole_sizes") {
            out.push(json!({"key":null,"value":null,"why":"UNMET two_hole_sizes: one diameter cannot tell a constant per-side offset from a chord effect, so no hole key is named. Measure a second diameter — hole_plate carries 4, 8 and 16 mm — and run this again."}));
        } else if route == "prusaslicer" {
            out.push(json!({"key":null,"value":null,"why":"prusaslicer has no hole-only compensation; the measured hole error is a CAD decision or a route change on this route"}));
        } else {
            out.push(json!({"key":"xy_hole_compensation","value":round(holes["per_side_offset_mm"].as_f64().unwrap(),2),"why":"positive makes holes bigger, so the correction is the per-side error as measured"}));
        }
    }
    if let Some(flare) = foot["flare_mm"].as_f64().filter(|f| *f > 0.0) {
        if foot["z_offset_fault"] == true {
            out.push(json!({"key":null,"value":null,"why":format!("flare is {} mm per side, over the 0.3 mm line: that is a Z offset fault, and compensating it in the slicer hides a nozzle that is too close (private background reference not included)",foot["per_side_mm"])}));
        } else {
            let _ = flare;
            out.push(json!({"key":"elefant_foot_compensation","value":round(foot["per_side_mm"].as_f64().unwrap(),2),"why":"the first-layer flare per side; the key has a floor of 0 and cannot grow a first layer that came out small"}));
        }
    }
    out
}

pub fn analyse(
    path: &Path,
    route: Option<&str>,
    physical_evidence: bool,
) -> Result<Value, QaFailure> {
    if let Some(route) = route
        && !["qidi_studio", "orca", "prusaslicer"].contains(&route)
    {
        return Err(refuse(
            "invalid_arguments",
            format!("unknown slicer route: {route}"),
            2,
        ));
    }
    let validated = docs_other::validate(path, false).map_err(|e| {
        refuse(
            "refused",
            format!("{} does not validate: {}", path.display(), e.message),
            2,
        )
    })?;
    if validated.schema != "3dp/measurement/1" {
        return Err(refuse(
            "refused",
            format!(
                "{} is {}; `3dp qa fit` reads 3dp/measurement/1",
                path.display(),
                validated.schema
            ),
            2,
        ));
    }
    if validated.records != 1 {
        return Err(refuse(
            "refused",
            format!(
                "{} carries {} records; give one measurement",
                path.display(),
                validated.records
            ),
            2,
        ));
    }
    let (source, data) = docs_input::read_one(path).map_err(|e| refuse("refused", e.message, 2))?;
    let rows = feature_rows(&data);
    let flagged: Vec<_> = rows
        .iter()
        .filter(|r| r["flagged_spread"] == true)
        .map(|r| r["id"].clone())
        .collect();
    let fits = axis_fits(&rows);
    let holes = holes(&rows);
    let foot = elephant_foot(&rows);
    let portability = portability(&data);
    let unmet: Vec<_> = validated
        .gates
        .iter()
        .filter(|g| g["ok"] == false)
        .map(|g| g["id"].clone())
        .collect();
    let ok = data["instrument"]["zeroed"] == true
        && flagged.is_empty()
        && (!physical_evidence || portability["portable"] == true);
    let mut payload = json!({"ok":ok,"source":source,"measurement_id":data["id"],"cad_rev":data["part"]["cad_rev"],"calibration_ref":data["print"]["calibration_ref"],"spread_limit_mm":SPREAD_LIMIT_MM,"flagged_spread":flagged,"features":rows,"axis_fits":fits,"holes":holes,"elephant_foot":foot,"evidence_portability":portability,"physical_evidence_required":physical_evidence,"gates_unmet":unmet});
    if physical_evidence && payload["evidence_portability"]["portable"] == false {
        payload["evidence_refusal"] = json!({"code":"relative_nested_ref","pointers":payload["evidence_portability"]["relative_refs"],"why":payload["evidence_portability"]["note"]});
    }
    if !flagged.is_empty() {
        payload["verdict_hint"] = json!({"rule":"R3","verdict":"remeasure","why":format!("spread above {SPREAD_LIMIT_MM} mm on {} is the instrument or the technique, not the print. Acting on it teaches the calibration record a lie.",flagged.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))});
    }
    if let Some(route) = route {
        payload["route"] = json!(route);
        if data["instrument"]["zeroed"] != true {
            payload["proposals"] = json!([]);
            payload["route_note"] = json!(
                "Zero the instrument and repeat the readings before calculating compensation."
            );
        } else if flagged.is_empty() {
            payload["proposals"] = json!(proposals(route, &fits, &holes, &foot, &unmet));
        } else {
            payload["proposals"] = json!([]);
            payload["route_note"] = json!(
                "no key is proposed while a spread is flagged: rule R3 is re-measure, and a correction derived from a noisy reading goes into the calibration record permanently."
            );
        }
    } else {
        payload["route"] = Value::Null;
        payload["proposals"] = json!([]);
        payload["route_note"] = json!(
            "no key is named without a route: the same correction is xy_contour_compensation on qidi_studio and orca and xy_size_compensation on prusaslicer. Pass --route."
        );
    }
    Ok(payload)
}

pub fn self_test() -> Value {
    let mut failed = Vec::new();
    let mut checks = 0usize;
    let root = std::env::temp_dir().join(format!("3dp-rs-qa-fit-{}", uuid::Uuid::new_v4()));
    let mut check = |name: &str, holds: bool| {
        checks += 1;
        if !holds {
            failed.push(name.to_owned());
        }
    };
    if let Err(error) = std::fs::create_dir_all(&root) {
        return json!({"checks":1,"failed":[format!("create scratch: {error}")]});
    }
    let outer = |id: &str, nominal: f64, readings: Vec<f64>| json!({"id":id,"kind":"outer","axis":"X","nominal_mm":nominal,"measured_mm":readings,"z_mm":10.0,"confidence":"measured"});
    let base = |features: Vec<Value>| json!({"schema":"3dp/measurement/1","id":"st-1","taken_utc":"2026-09-22T14:02:11Z","part":{"design_id":"coupon-plate","cad_rev":"v3"},"print":{"material":{"type":"PLA"},"nozzle_mm":0.4,"layer_height_mm":0.16,"calibration_ref":"calibration.toml#2026-09-22"},"instrument":{"tool":"digital_caliper","resolution_mm":0.01,"zeroed":true},"features":features});
    let two = base(vec![
        outer("x20", 20.0, vec![20.14, 20.15, 20.13]),
        outer("x100", 100.0, vec![100.30, 100.31, 100.29]),
    ]);
    let mut unzeroed = two.clone();
    unzeroed["instrument"]["zeroed"] = json!(false);
    let mut uncertain = two.clone();
    uncertain["features"][1]["confidence"] = json!("low_confidence");
    uncertain["features"][1]["note"] = json!("Thin wall deflected under pressure.");
    let cases = [
        ("two", two),
        ("unzeroed", unzeroed),
        ("uncertain", uncertain),
        ("one", base(vec![outer("x20", 20.0, vec![20.14, 20.15])])),
        (
            "noisy",
            base(vec![
                outer("x20", 20.0, vec![20.05, 20.30, 20.11]),
                outer("x100", 100.0, vec![100.30, 100.31]),
            ]),
        ),
    ];
    for (name, doc) in cases {
        let path = root.join(format!("{name}.json"));
        if std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).is_err() {
            check(name, false);
            continue;
        }
        match analyse(&path, Some("qidi_studio"), false) {
            Ok(result) if name == "two" => {
                check(
                    "two sizes resolve scale",
                    (result["axis_fits"][0]["scale"].as_f64().unwrap() - 1.002).abs() < 1e-6,
                );
                check(
                    "two sizes resolve offset",
                    (result["axis_fits"][0]["offset_mm"].as_f64().unwrap() - 0.1).abs() < 1e-6,
                );
                check(
                    "two sizes name contour",
                    result["proposals"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|p| p["key"] == "xy_contour_compensation"),
                );
                check("two sizes pass", result["ok"] == true);
            }
            Ok(result) if name == "unzeroed" => {
                check(
                    "an unzeroed instrument cannot support compensation",
                    result["ok"] == false && result["proposals"] == json!([]),
                );
            }
            Ok(result) if name == "one" || name == "uncertain" => {
                check(
                    &format!("{name}: one reliable size refuses scale"),
                    result["axis_fits"][0]["scale"].is_null(),
                );
                check(
                    &format!("{name}: one reliable size names no correction"),
                    result["proposals"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|p| p["key"].is_null()),
                );
            }
            Ok(result) => {
                check(
                    "spread is flagged",
                    result["flagged_spread"] == json!(["x20"]),
                );
                check(
                    "noisy readings name no key",
                    result["proposals"] == json!([]),
                );
                check("noisy readings fail", result["ok"] == false);
            }
            Err(error) => check(&format!("{name}: {}", error.message), false),
        }
    }
    let _ = std::fs::remove_dir_all(root);
    json!({"checks":checks,"failed":failed})
}
