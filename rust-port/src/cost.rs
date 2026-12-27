//! Offline QIDI result economics. All quantities come from supplied evidence.

use crate::evidence::digest_bytes;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MEASUREMENT_BASIS: &str = "QIDI slicer estimates, not measured physical consumption";
const MATERIAL_SCOPE: &str = "main_used_g includes model AND supports. overhead_g = total - main; not purge-only or all discarded material. Support/purge/tower grams are not separately available from this report. Negative remainders within two float32 ULPs are reported as zero; raw estimates are retained.";
const TIME_SCOPE: &str = "Flush and Prime tower are subsets of total time. Total minus main also includes preparation; it is not pure switching time.";
const COST_SCOPE: &str = "Material overhead is included in material; flush/tower time costs are included in machine, never added twice. Uniform price/kg across all supplied filaments. Machine rate may include electricity; no additional energy charge. Adhesive, failure allowance and other consumables excluded.";
const COMPARISON_SCOPE: &str = "Scenario difference, not isolated switching causality. Supply equal finished quantities and comparable profiles. Separate parts may change geometry, supports, bed preparation and assembly work; these are part of this comparison.";

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn as_f64(self) -> f64 {
        match self {
            Self::Int(n) => n as f64,
            Self::Float(n) => n,
        }
    }
    fn add(self, other: Self) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a
                .checked_add(b)
                .map_or(Self::Float(a as f64 + b as f64), Self::Int),
            _ => Self::Float(self.as_f64() + other.as_f64()),
        }
    }
    fn sub(self, other: Self) -> Self {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => a
                .checked_sub(b)
                .map_or(Self::Float(a as f64 - b as f64), Self::Int),
            _ => Self::Float(self.as_f64() - other.as_f64()),
        }
    }
}

fn invalid(message: impl Into<String>) -> String {
    message.into()
}

fn number(
    value: Option<&Value>,
    field: &str,
    optional: bool,
    integer: bool,
) -> Result<Option<Num>, String> {
    if optional && (value.is_none() || value == Some(&Value::Null)) {
        return Ok(None);
    }
    let Some(value) = value else {
        return Err(invalid(format!(
            "{field} must be a finite nonnegative {}",
            if integer { "integer" } else { "number" }
        )));
    };
    let parsed = if let Some(n) = value.as_i64() {
        Some(Num::Int(n))
    } else if !integer {
        value.as_f64().map(Num::Float)
    } else {
        None
    };
    match parsed {
        Some(n) if n.as_f64().is_finite() && n.as_f64() >= 0.0 => Ok(Some(n)),
        _ => Err(invalid(format!(
            "{field} must be a finite nonnegative {}",
            if integer { "integer" } else { "number" }
        ))),
    }
}

fn required(value: Option<&Value>, field: &str, integer: bool) -> Result<Num, String> {
    number(value, field, false, integer)?.ok_or_else(|| invalid(format!("{field} is required")))
}

fn total(values: impl Iterator<Item = Option<Num>>) -> Option<Num> {
    values
        .into_iter()
        .try_fold(Num::Int(0), |acc, value| Some(acc.add(value?)))
}

fn difference(a: Option<Num>, b: Option<Num>) -> Option<Num> {
    Some(a?.sub(b?))
}

fn remainder(total: Num, main: Option<Num>, field: &str) -> Result<Option<Num>, String> {
    let Some(main) = main else {
        return Ok(None);
    };
    let result = total.sub(main);
    if result.as_f64() >= 0.0 {
        return Ok(Some(result));
    }
    let greater = total.as_f64().max(main.as_f64());
    let exponent = if greater == 0.0 {
        0
    } else {
        greater.log2().floor() as i32 + 1
    };
    let tolerance = 2.0_f64.powi((exponent - 23).max(-148));
    if -result.as_f64() > tolerance {
        return Err(invalid(format!("{field} exceeds total")));
    }
    Ok(Some(Num::Float(0.0)))
}

fn optional_num(row: &Value, key: &str) -> Option<Num> {
    row.get(key)
        .and_then(|value| number(Some(value), key, true, false).ok().flatten())
}

fn get_num(row: &Value, key: &str) -> Result<Option<Num>, String> {
    number(row.get(key), key, true, false)
}

pub fn analyse_qidi(raw: &Value) -> Result<Value, String> {
    let Some(root) = raw.as_object() else {
        return Err(invalid(
            "Expected a successful QIDI result.json (return_code=0)",
        ));
    };
    if root.get("return_code").and_then(Value::as_i64) != Some(0)
        || root.get("return_code").is_some_and(Value::is_boolean)
    {
        return Err(invalid(
            "Expected a successful QIDI result.json (return_code=0)",
        ));
    }
    let Some(plates) = root
        .get("sliced_plates")
        .and_then(Value::as_array)
        .filter(|p| !p.is_empty())
    else {
        return Err(invalid("sliced_plates must be a nonempty array"));
    };
    let mut rows = Vec::new();
    let mut seen_plates = HashSet::new();
    for (index, plate) in plates.iter().enumerate() {
        let Some(p) = plate.as_object() else {
            return Err(invalid(format!("sliced_plates[{index}] must be an object")));
        };
        let default_id = json!(index + 1);
        let plate_id = required(p.get("id").or(Some(&default_id)), "plate.id", true)?;
        let id = plate_id.as_f64() as i64;
        if !seen_plates.insert(id) {
            return Err(invalid(format!("Duplicate plate id: {id}")));
        }
        let Some(filaments) = p
            .get("filaments")
            .and_then(Value::as_array)
            .filter(|f| !f.is_empty())
        else {
            return Err(invalid(format!("Plate {id} has no filament usage")));
        };
        let mut materials = Vec::new();
        let mut seen = HashSet::new();
        for entry in filaments {
            let Some(e) = entry.as_object() else {
                return Err(invalid("Each filament must be an object"));
            };
            let fid = required(e.get("id"), "filament.id", true)?;
            let fid_i = fid.as_f64() as i64;
            if fid_i < 1 || !seen.insert(fid_i) {
                return Err(invalid(
                    "Filament ids must be unique positive integers within a plate",
                ));
            }
            let used = required(e.get("total_used_g"), "total_used_g", false)?;
            let main = number(e.get("main_used_g"), "main_used_g", true, false)?;
            let overhead = remainder(used, main, "main_used_g")?;
            materials.push(json!({"id": fid, "total_g": used, "model_and_support_g": main, "overhead_g": overhead}));
        }
        let times = p.get("feature_type_times");
        if times.is_some_and(|t| !t.is_null() && !t.is_object()) {
            return Err(invalid("feature_type_times must be an object"));
        }
        if let Some(times) = times.and_then(Value::as_object) {
            for (role, value) in times {
                required(Some(value), &format!("feature_type_times.{role}"), false)?;
            }
        }
        let duration = required(p.get("total_predication"), "total_predication", false)?;
        let main_time = number(p.get("main_predication"), "main_predication", true, false)?;
        let other_time = remainder(duration, main_time, "main_predication")?;
        let changes = number(
            p.get("filament_change_times"),
            "filament_change_times",
            true,
            true,
        )?;
        let row = json!({
            "plate_id": plate_id, "filaments": materials, "filament_changes": changes,
            "total_g": total(materials.iter().map(|m| optional_num(m, "total_g"))),
            "model_and_support_g": total(materials.iter().map(|m| optional_num(m, "model_and_support_g"))),
            "overhead_g": total(materials.iter().map(|m| optional_num(m, "overhead_g"))),
            "time_s": duration, "preparation_and_flush_tower_s": other_time,
            "flush_s": times.and_then(|t| t.get("Flush")),
            "prime_tower_s": times.and_then(|t| t.get("Prime tower")),
        });
        rows.push(row);
    }
    let mut result = aggregate(&rows)?;
    result
        .as_object_mut()
        .unwrap()
        .insert("plates".to_owned(), json!(rows));
    Ok(result)
}

const SUM_KEYS: [&str; 8] = [
    "filament_changes",
    "total_g",
    "model_and_support_g",
    "overhead_g",
    "time_s",
    "preparation_and_flush_tower_s",
    "flush_s",
    "prime_tower_s",
];

fn aggregate(rows: &[Value]) -> Result<Value, String> {
    let mut out = Map::new();
    for key in SUM_KEYS {
        let mut nums = Vec::new();
        for row in rows {
            nums.push(get_num(row, key)?);
        }
        out.insert(key.to_owned(), json!(total(nums.into_iter())));
    }
    let total_g = get_num(&Value::Object(out.clone()), "total_g")?;
    let overhead = get_num(&Value::Object(out.clone()), "overhead_g")?;
    let percent = if let (Some(t), Some(o)) = (total_g, overhead) {
        (t.as_f64() != 0.0).then(|| 100.0 * o.as_f64() / t.as_f64())
    } else {
        None
    };
    out.insert("time_basis".to_owned(), json!("total_estimated"));
    out.insert("overhead_percent_of_total".to_owned(), json!(percent));
    for key in ["purge_only_g", "support_only_g", "all_discarded_g"] {
        out.insert(key.to_owned(), Value::Null);
    }
    out.insert("measurement_basis".to_owned(), json!(MEASUREMENT_BASIS));
    out.insert("material_scope".to_owned(), json!(MATERIAL_SCOPE));
    out.insert("time_scope".to_owned(), json!(TIME_SCOPE));
    Ok(Value::Object(out))
}

#[derive(Debug, Clone, Serialize)]
pub struct Rates {
    pub price_per_kg: Option<f64>,
    pub machine_hourly: Option<f64>,
    pub labor_hourly: Option<f64>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CostRequest {
    pub results: Vec<PathBuf>,
    pub baseline: Vec<PathBuf>,
    pub rates: Rates,
    pub assembly_minutes: Option<f64>,
    pub baseline_assembly_minutes: Option<f64>,
}

impl CostRequest {
    pub fn validate(&self) -> Result<(), String> {
        if self.results.is_empty() {
            return Err(invalid("At least one candidate result is required"));
        }
        for (name, value) in [
            ("price_per_kg", self.rates.price_per_kg),
            ("machine_hourly", self.rates.machine_hourly),
            ("labor_hourly", self.rates.labor_hourly),
            ("assembly_minutes", self.assembly_minutes),
            ("baseline_assembly_minutes", self.baseline_assembly_minutes),
        ] {
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return Err(invalid(format!(
                    "{name} must be a finite nonnegative number"
                )));
            }
        }
        if (self.rates.price_per_kg.is_some()
            || self.rates.machine_hourly.is_some()
            || self.rates.labor_hourly.is_some())
            && self
                .rates
                .currency
                .as_deref()
                .is_none_or(|c| c.trim().is_empty())
        {
            return Err(invalid("--currency is required with monetary rates"));
        }
        if self.baseline.is_empty() && self.baseline_assembly_minutes.is_some() {
            return Err(invalid("--baseline-assembly-minutes requires --baseline"));
        }
        if self.rates.labor_hourly.is_some()
            && (self.assembly_minutes.is_none()
                || (!self.baseline.is_empty() && self.baseline_assembly_minutes.is_none()))
        {
            return Err(invalid(
                "With --labor-hourly, supply explicit assembly minutes for every scenario (0 if none)",
            ));
        }
        Ok(())
    }
}

fn scenario(
    paths: &[PathBuf],
    rates: &Rates,
    assembly_minutes: Option<f64>,
) -> Result<Value, String> {
    let mut seen = HashSet::new();
    let mut reports = Vec::new();
    let mut jobs = 0;
    for path in paths {
        let resolved = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if !seen.insert(resolved.clone()) {
            return Err(invalid(
                "The same result file was supplied twice in one scenario",
            ));
        }
        let bytes = fs::read(&resolved).map_err(|e| format!("{}: {e}", resolved.display()))?;
        let raw: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("{}: invalid JSON: {e}", resolved.display()))?;
        let mut report = analyse_qidi(&raw)?;
        jobs += report["plates"].as_array().unwrap().len();
        let source = json!({"path": resolved, "sha256": digest_bytes(&bytes)});
        report
            .as_object_mut()
            .unwrap()
            .insert("source".to_owned(), source);
        reports.push(report);
    }
    let mut out = aggregate(&reports)?;
    let cost = costs(&out, rates, assembly_minutes)?;
    let map = out.as_object_mut().unwrap();
    map.insert("reports".to_owned(), json!(reports));
    map.insert("jobs".to_owned(), json!(jobs));
    map.insert("assembly_minutes".to_owned(), json!(assembly_minutes));
    map.insert("cost".to_owned(), cost);
    Ok(out)
}

fn product(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    Some(a? * b?)
}

fn costs(row: &Value, rates: &Rates, assembly_minutes: Option<f64>) -> Result<Value, String> {
    let field =
        |name: &str| -> Result<Option<f64>, String> { Ok(get_num(row, name)?.map(Num::as_f64)) };
    let material = product(field("total_g")?.map(|v| v / 1000.0), rates.price_per_kg);
    let machine = product(field("time_s")?.map(|v| v / 3600.0), rates.machine_hourly);
    let assembly = product(assembly_minutes.map(|v| v / 60.0), rates.labor_hourly);
    let material_overhead = product(field("overhead_g")?.map(|v| v / 1000.0), rates.price_per_kg);
    let flush_machine = product(field("flush_s")?.map(|v| v / 3600.0), rates.machine_hourly);
    let prime_tower_machine = product(
        field("prime_tower_s")?.map(|v| v / 3600.0),
        rates.machine_hourly,
    );
    let components = [
        ("material", material),
        ("machine", machine),
        ("assembly", assembly),
    ];
    let included: Vec<&str> = components
        .iter()
        .filter(|(_, v)| v.is_some())
        .map(|(k, _)| *k)
        .collect();
    let unpriced: Vec<&str> = components
        .iter()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| *k)
        .collect();
    let subtotal =
        (!included.is_empty()).then(|| components.iter().filter_map(|(_, v)| *v).sum::<f64>());
    Ok(json!({
        "material": material, "machine": machine, "assembly": assembly,
        "material_overhead": material_overhead, "flush_machine": flush_machine,
        "prime_tower_machine": prime_tower_machine, "currency": rates.currency,
        "priced_subtotal": subtotal, "included_components": included,
        "unpriced_components": unpriced, "scope": COST_SCOPE,
    }))
}

fn compare(
    candidate: &Value,
    baseline: &Value,
    labor_hourly: Option<f64>,
) -> Result<Value, String> {
    let mut delta = Map::new();
    for key in [
        "filament_changes",
        "total_g",
        "model_and_support_g",
        "overhead_g",
        "time_s",
    ] {
        delta.insert(
            key.to_owned(),
            json!(difference(
                get_num(candidate, key)?,
                get_num(baseline, key)?
            )),
        );
    }
    let mut cost_delta = Map::new();
    for key in ["material", "machine", "assembly", "material_overhead"] {
        cost_delta.insert(
            key.to_owned(),
            json!(difference(
                get_num(&candidate["cost"], key)?,
                get_num(&baseline["cost"], key)?
            )),
        );
    }
    let same_scope =
        candidate["cost"]["included_components"] == baseline["cost"]["included_components"];
    cost_delta.insert(
        "priced_subtotal".to_owned(),
        json!(if same_scope {
            difference(
                get_num(&candidate["cost"], "priced_subtotal")?,
                get_num(&baseline["cost"], "priced_subtotal")?,
            )
        } else {
            None
        }),
    );
    delta.insert("cost".to_owned(), Value::Object(cost_delta));
    let print_saving = total(["material", "machine"].into_iter().map(|key| {
        difference(
            get_num(&baseline["cost"], key).ok().flatten(),
            get_num(&candidate["cost"], key).ok().flatten(),
        )
    }));
    let break_even = match (print_saving, labor_hourly) {
        (Some(saving), Some(rate)) if rate > 0.0 => Some(saving.as_f64().max(0.0) / rate * 60.0),
        _ => None,
    };
    Ok(json!({
        "direction": "candidate minus baseline; negative means candidate uses/costs less",
        "delta": delta,
        "additional_candidate_assembly_break_even_minutes": break_even,
        "scope": COMPARISON_SCOPE,
    }))
}

pub fn round_public(value: &mut Value) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            for child in map.values_mut() {
                round_public(child)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                round_public(child)?;
            }
        }
        Value::Number(n) if n.is_f64() => {
            let f = n.as_f64().unwrap();
            if !f.is_finite() {
                return Err(invalid(
                    "Calculated value exceeds the supported numeric range",
                ));
            }
            *value = json!((f * 1_000_000.0).round_ties_even() / 1_000_000.0);
        }
        _ => {}
    }
    Ok(())
}

pub fn report(request: &CostRequest) -> Result<(Value, Vec<crate::envelope::Warning>), String> {
    request.validate()?;
    let candidate = scenario(&request.results, &request.rates, request.assembly_minutes)?;
    let baseline = if request.baseline.is_empty() {
        None
    } else {
        Some(scenario(
            &request.baseline,
            &request.rates,
            request.baseline_assembly_minutes,
        )?)
    };
    let comparison = baseline
        .as_ref()
        .map(|b| compare(&candidate, b, request.rates.labor_hourly))
        .transpose()?;
    let mut warnings = vec![crate::envelope::Warning {
        code: "waste_breakdown_unavailable".to_owned(),
        message: "QIDI result.json cannot separate purge, tower and support grams. Report overhead separately; do not call it total waste or pure switching loss.".to_owned(),
    }];
    for (name, row) in [
        ("candidate", Some(&candidate)),
        ("baseline", baseline.as_ref()),
    ] {
        if row.is_some_and(|r| r["filament_changes"].is_null()) {
            warnings.push(crate::envelope::Warning {
                code: "switch_count_unavailable".to_owned(),
                message: format!("{name}: missing switch count is unknown, not zero."),
            });
        }
    }
    let mut payload = json!({"rates": request.rates, "candidate": candidate, "baseline": baseline, "comparison": comparison});
    round_public(&mut payload)?;
    Ok((payload, warnings))
}

pub fn request_for_fixture(root: &Path) -> CostRequest {
    CostRequest {
        results: vec![root.join("part.json"), root.join("part2.json")],
        baseline: vec![root.join("multi.json")],
        rates: Rates {
            price_per_kg: Some(20.0),
            machine_hourly: Some(2.0),
            labor_hourly: Some(30.0),
            currency: Some("CHF".to_owned()),
        },
        assembly_minutes: Some(3.0),
        baseline_assembly_minutes: Some(0.0),
    }
}
