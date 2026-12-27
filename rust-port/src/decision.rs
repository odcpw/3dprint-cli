//! Currentness of scoped artwork decisions, resolved from the exact saved evidence.

use crate::evidence::{Artifact, artifact, digest, verify, write_json};
use crate::{jobs, recipe, repository, status};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct DecisionFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl DecisionFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

fn invalid(code: &'static str, message: impl Into<String>) -> DecisionFailure {
    DecisionFailure::new(code, message, 2)
}

fn as_artifact(value: &Value) -> Result<Artifact, DecisionFailure> {
    serde_json::from_value(value.clone())
        .map_err(|_| invalid("decision_evidence", "Expected path/SHA artifact."))
}

fn read_bound(value: &Value) -> Result<Value, DecisionFailure> {
    let item = as_artifact(value)?;
    let path = verify(&item).map_err(|_| {
        DecisionFailure::new(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", item.path.display()),
            5,
        )
    })?;
    let data = fs::read(&path).map_err(|error| invalid("missing_file", error.to_string()))?;
    serde_json::from_slice(&data).map_err(|error| invalid("invalid_json", error.to_string()))
}

fn exact_artifact(value: &Value) -> bool {
    value.as_object().is_some_and(|item| {
        item.len() == 2 && item["path"].is_string() && item["sha256"].is_string()
    })
}

fn decision_request(source: &Value) -> Result<(Value, Artifact), DecisionFailure> {
    let binding = as_artifact(source)?;
    let mut request = read_bound(source)?;
    let required = [
        "schema",
        "scope",
        "verdict",
        "reviewer",
        "reason",
        "recipe",
        "review_attempt",
        "features",
        "exceptions",
    ];
    let valid = request.as_object().is_some_and(|data| {
        required.iter().all(|key| data.contains_key(*key))
            && data
                .keys()
                .all(|key| required.contains(&key.as_str()) || key == "physical_evidence")
            && data["schema"] == "3dp/review-decision/1"
    });
    if !valid {
        return Err(invalid(
            "decision_schema",
            "Expected 3dp/review-decision/1 with exact documented fields.",
        ));
    }
    if !matches!(
        request["scope"].as_str(),
        Some("shape" | "materials" | "manufacturing")
    ) || !matches!(
        request["verdict"].as_str(),
        Some("accepted" | "rejected" | "unchecked")
    ) {
        return Err(invalid(
            "decision_scope",
            "Unknown review scope or verdict.",
        ));
    }
    for key in ["reviewer", "reason", "review_attempt"] {
        if !request[key]
            .as_str()
            .is_some_and(|value| (1..=4000).contains(&value.trim().chars().count()))
        {
            return Err(invalid(
                "decision_field",
                format!("{key} must be nonempty text."),
            ));
        }
    }
    if !request["features"].as_object().is_some_and(|items| {
        items.len() <= 256
            && items.iter().all(|(key, value)| {
                !key.is_empty()
                    && matches!(value.as_str(), Some("accepted" | "rejected" | "unchecked"))
            })
    }) {
        return Err(invalid(
            "decision_features",
            "Features must map names to accepted/rejected/unchecked.",
        ));
    }
    if !request["exceptions"].as_array().is_some_and(|items| {
        items.len() <= 32
            && items.iter().all(|value| {
                value
                    .as_str()
                    .is_some_and(|text| (1..=2000).contains(&text.chars().count()))
            })
    }) {
        return Err(invalid(
            "decision_exceptions",
            "Exceptions must be bounded text entries.",
        ));
    }
    if !exact_artifact(&request["recipe"]) {
        return Err(invalid(
            "decision_recipe",
            "Recipe must be an exact path/SHA artifact.",
        ));
    }
    let recipe = as_artifact(&request["recipe"])?;
    verify(&recipe).map_err(|_| {
        DecisionFailure::new(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", recipe.path.display()),
            5,
        )
    })?;
    if let Some(evidence) = request.get("physical_evidence") {
        if request["scope"] != "manufacturing" {
            return Err(invalid(
                "decision_evidence",
                "Physical evidence belongs only to a manufacturing decision.",
            ));
        }
        if !exact_artifact(evidence) {
            return Err(invalid(
                "decision_evidence",
                "Physical evidence must be an exact path/SHA artifact.",
            ));
        }
        let path = PathBuf::from(evidence["path"].as_str().unwrap());
        let path = if path.is_absolute() {
            path
        } else {
            binding.path.parent().unwrap().join(path)
        };
        let path = path
            .canonicalize()
            .map_err(|error| invalid("missing_file", error.to_string()))?;
        let normalized = json!({"path":path,"sha256":evidence["sha256"]});
        let document = read_bound(&normalized)?;
        if document["schema"] != "3dp/measurement/1" {
            return Err(invalid(
                "decision_evidence",
                "Physical evidence must be a 3dp/measurement/1 document.",
            ));
        }
        request["physical_evidence"] = normalized;
    }
    Ok((request, binding))
}

fn scope_value<'a>(value: &'a Value, key: &str) -> Result<&'a Value, DecisionFailure> {
    value
        .get(key)
        .ok_or_else(|| invalid("decision_field", format!("Missing {key}.")))
}

fn inputs(
    request: &Value,
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
    history: &[Value],
    sliced: Option<&Value>,
) -> Result<(Value, Vec<String>), DecisionFailure> {
    let recipe_item = as_artifact(&request["recipe"])?;
    verify(&recipe_item).map_err(|_| {
        DecisionFailure::new(
            "artifact_changed",
            format!(
                "Artifact changed or disappeared: {}",
                recipe_item.path.display()
            ),
            5,
        )
    })?;
    let (intent, binding) = recipe::load(&recipe_item.path)
        .map_err(|error| DecisionFailure::new(error.code, error.message, error.exit_code))?;
    if serde_json::to_value(binding).unwrap() != request["recipe"] {
        return Err(DecisionFailure::new(
            "decision_recipe",
            "Recipe binding changed.",
            5,
        ));
    }
    let scope = request["scope"].as_str().unwrap();
    let mut problems = Vec::new();
    let record = history
        .iter()
        .find(|record| {
            record["attempt"] == request["review_attempt"] && record.get("page").is_some()
        })
        .ok_or_else(|| {
            invalid(
                "decision_review",
                "Select a saved review of this exact geometry.",
            )
        })?;
    if record["review_geometry"] != candidate["mesh"] {
        return Err(invalid(
            "decision_review",
            "Select a saved review of this exact geometry.",
        ));
    }
    let index = if scope == "materials" { 2 } else { 0 };
    let rendered = record["renders"]
        .as_array()
        .and_then(|items| items.get(index))
        .ok_or_else(|| {
            invalid(
                "decision_render",
                "Required geometry/material render is missing.",
            )
        })?;
    let expected_mesh = if scope == "materials" {
        regions.and_then(|item| item.get("glb"))
    } else {
        candidate.get("mesh")
    };
    if expected_mesh.is_none() || rendered["key"][0] != expected_mesh.unwrap()["sha256"] {
        return Err(invalid(
            "decision_render",
            "Review render does not show the current scoped artifact.",
        ));
    }
    let root = repository::root()
        .map_err(|error| DecisionFailure::new(error.code, error.message, error.exit_code))?;
    let renderer = digest(&root.join("kernel/blender/render-views.py"))
        .map_err(|error| invalid("missing_file", error.to_string()))?;
    if rendered["key"][2] != renderer {
        problems.push("Renderer implementation changed.".to_owned());
    }
    let empty = json!({});
    let references = record["review_dependencies"]["inputs"]
        .get("references")
        .unwrap_or(&empty);
    for reference in intent["references"].as_array().unwrap() {
        let view = match reference["direction"].as_str().unwrap() {
            "-Y" => "front",
            "+Y" => "back",
            "+X" => "left",
            "-X" => "right",
            "+Z" => "top",
            "-Z" => "bottom",
            _ => "unknown",
        };
        if rendered["images"].get(view).is_none() {
            problems.push(format!("Missing render view: {view}"));
        }
        if references[view]["sha256"] != reference["image"]["sha256"] {
            problems.push(format!("Missing or different reference view: {view}"));
        }
    }
    let kinds: &[&str] = if scope == "materials" {
        &["colour"]
    } else {
        &["geometry", "text", "opening"]
    };
    let mut features = BTreeSet::new();
    for feature in intent["protected_features"].as_array().unwrap() {
        if kinds.contains(&feature["kind"].as_str().unwrap()) {
            features.insert(feature["name"].as_str().unwrap().to_owned());
        }
    }
    if scope == "materials" {
        for region in intent["regions"].as_array().unwrap() {
            features.insert(region["name"].as_str().unwrap().to_owned());
        }
    }
    for feature in features {
        if request["features"].get(&feature) != Some(&json!("accepted")) {
            problems.push(format!("Required feature not accepted: {feature}"));
        }
    }
    if request["features"]
        .as_object()
        .unwrap()
        .values()
        .any(|value| value != "accepted")
    {
        problems.push("Submitted features include rejected/unchecked items.".to_owned());
    }
    if !request["exceptions"].as_array().unwrap().is_empty() {
        problems.push("Unresolved exceptions remain.".to_owned());
    }
    let mut value = json!({
        "scope":scope,"candidate_id":scope_value(candidate,"id")?,"geometry":scope_value(candidate,"mesh")?,
        "recipe":request["recipe"],"intent":intent,"page":scope_value(record,"page")?,"render":rendered,
        "references":references,"implementation":artifact(&root.join("rust-port/src/decision.rs"))
            .map_err(|error|invalid("missing_artifact",error.to_string()))?
    });
    if scope == "materials" {
        let regions =
            regions.ok_or_else(|| invalid("decision_colours", "No current colour version."))?;
        if let Some(reason) = status::colours_stale(candidate, regions)
            .map_err(|error| DecisionFailure::new(error.code, error.message, error.exit_code))?
        {
            problems.push(reason);
        }
        let mut colours = Map::new();
        for key in ["dependencies", "blend", "glb", "report", "region_registry"] {
            colours.insert(
                key.to_owned(),
                regions.get(key).cloned().unwrap_or(Value::Null),
            );
        }
        value["colours"] = Value::Object(colours);
        let colour_report = read_bound(scope_value(regions, "report")?)?;
        let registry = regions.get("region_registry").unwrap_or(&Value::Null);
        if registry.is_null() || registry.as_object().is_some_and(Map::is_empty) {
            problems.push("Named region identity is missing.".to_owned());
        }
        if colour_report["unresolved_region_faces"].as_i64() != Some(0) {
            problems.push("Unresolved colour faces remain.".to_owned());
        }
        let materials: HashMap<_, _> = registry["materials"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| {
                Some((
                    item["id"].as_str()?.to_owned(),
                    item["hex"].as_str()?.to_lowercase(),
                ))
            })
            .collect();
        if intent["materials"].as_array().unwrap().iter().any(|item| {
            materials.get(item["name"].as_str().unwrap())
                != Some(&item["display_rgb"].as_str().unwrap().to_lowercase())
        }) {
            problems.push("Design materials differ from recipe.".to_owned());
        }
    }
    if scope == "manufacturing" {
        value["checks"] = json!({
            "check_dependencies":candidate.get("check_dependencies"),
            "inspection":candidate.get("inspection"),"export_check":candidate.get("export_check")
        });
        if let Some(reason) = status::checks_stale(candidate, &spec["height_mm"])
            .map_err(|error| DecisionFailure::new(error.code, error.message, error.exit_code))?
        {
            problems.push(reason);
        }
        if candidate["checks_passed"] != true {
            problems.push("Required geometry checks did not pass.".to_owned());
        }
        for key in ["inspection", "export_check"] {
            let Some(item) = candidate.get(key).filter(|item| !item.is_null()) else {
                problems.push(format!("Missing {key}"));
                continue;
            };
            let report = read_bound(item)?;
            let gates = report["gates"].as_object();
            if report["source_sha256"] != candidate["mesh"]["sha256"]
                || report["ok"] != true
                || !gates.is_some_and(|gates| {
                    !gates.is_empty() && gates.values().all(|item| item == true)
                })
            {
                problems.push(format!("Failed, unchecked or mismatched {key}"));
            }
            if key == "export_check"
                && (report["intersections"]["complete"] != true
                    || report["intersections"]["status"] != "clear")
            {
                problems.push("Intersection evidence is incomplete or not clear.".to_owned());
            }
        }
        value["slice"] = sliced.cloned().unwrap_or(Value::Null);
        if !sliced.is_some_and(|sliced| {
            sliced["recipe"] == request["recipe"] && sliced["spatially_verified"] == true
        }) {
            problems.push("Exact recipe requires a current spatially verified slice.".to_owned());
        } else if let Some(sliced) = sliced {
            let paths = read_bound(scope_value(sliced, "toolpaths")?)?;
            if paths["spatially_verified"] != true
                || paths["gcode"] != sliced["gcode"]
                || paths["project"]["artifact"] != sliced["project"]
                || paths["project"]["matches_analyzed_gcode"] != true
                || paths.get("expectations") != sliced.get("expectations")
            {
                problems.push("Spatial evidence/project does not match the slice.".to_owned());
            }
        }
        if let Some(evidence) = request.get("physical_evidence") {
            value["physical_evidence"] = evidence.clone();
            let document = read_bound(evidence)?;
            if !document["print"].is_object()
                || document["print"]["gcode_sha256"]
                    != sliced.unwrap_or(&Value::Null)["gcode"]["sha256"]
            {
                problems.push("Physical evidence measures a different print.".to_owned());
            }
        }
    }
    jobs::verify_dependencies(&value)
        .map_err(|error| DecisionFailure::new(error.code, error.message, error.exit_code))?;
    Ok((value, problems))
}

pub fn summaries(
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
    history: &[Value],
    sliced: Option<&Value>,
) -> Value {
    let mut result = json!({
        "shape":{"state":"unchecked","reviewed":false},
        "materials":{"state":"unchecked","reviewed":false},
        "manufacturing":{"state":"unchecked","reviewed":false}
    });
    let mut seen = HashSet::new();
    for record in history.iter().rev() {
        let Some(item) = record.get("decision").filter(|item| !item.is_null()) else {
            continue;
        };
        let Some(scope) = record["decision_scope"]
            .as_str()
            .filter(|scope| matches!(*scope, "shape" | "materials" | "manufacturing"))
        else {
            continue;
        };
        if !seen.insert(scope) {
            continue;
        }
        let checked = (|| -> Result<Value, DecisionFailure> {
            let saved = read_bound(item)?;
            let (request, _) = decision_request(scope_value(&saved, "request")?)?;
            let (mut expected, problems) =
                inputs(&request, spec, candidate, regions, history, sliced)?;
            let old = &saved["dependencies"]["inputs"]["implementation"];
            if old["path"]
                .as_str()
                .is_some_and(|path| path.ends_with("threedp/review.py"))
                && old["sha256"]
                    == "0746425c7f6e231c8785d1782dcf10f1d3f87c1b0286c1c0047f210f9828603d"
            {
                expected["implementation"] = old.clone();
            }
            let mut reason = jobs::stale_reason(&saved["dependencies"], &expected);
            if saved["verdict"] == "accepted" && !problems.is_empty() {
                reason = Some(problems.join("; "));
            }
            Ok(
                json!({"state":if reason.is_some() {"stale"} else {saved["verdict"].as_str().unwrap_or("unchecked")},
                "reviewed":true,"decision":item,"reviewer":saved["reviewer"],
                "reason":reason.unwrap_or_else(|| saved["reason"].as_str().unwrap_or_default().to_owned())}),
            )
        })();
        result[scope] = match checked {
            Ok(value) => value,
            Err(error) => {
                json!({"state":"stale","reviewed":true,"decision":item,"reason":error.message})
            }
        };
    }
    result
}

pub fn validate_request(path: &Path) -> Result<(Value, Artifact), DecisionFailure> {
    let source = artifact(path).map_err(|error| invalid("missing_artifact", error.to_string()))?;
    decision_request(&serde_json::to_value(source).unwrap())
}

pub fn decide_validated(
    validated: (&Value, &Artifact),
    spec: &Value,
    candidate: &Value,
    regions: Option<&Value>,
    history: &[Value],
    sliced: Option<&Value>,
    directory: &Path,
) -> Result<Artifact, DecisionFailure> {
    let (request, source) = validated;
    let (expected, problems) = inputs(request, spec, candidate, regions, history, sliced)?;
    if request["verdict"] == "accepted" && !problems.is_empty() {
        return Err(invalid("acceptance_blocked", problems.join("; ")));
    }
    let dependencies = jobs::bind(&expected)
        .map_err(|error| DecisionFailure::new(error.code, error.message, error.exit_code))?;
    let saved = json!({
        "schema":"3dp/scoped-review/1","request":source,"scope":request["scope"],
        "verdict":request["verdict"],"reviewer":request["reviewer"],"reason":request["reason"],
        "features":request["features"],"exceptions":request["exceptions"],
        "evidence_gaps":problems,"dependencies":dependencies,
        "physically_verified":request.get("physical_evidence").is_some()
    });
    verify(source).map_err(|_| {
        DecisionFailure::new(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", source.path.display()),
            5,
        )
    })?;
    let output = directory.join("decision.json");
    write_json(&output, &saved).map_err(|error| invalid("os_error", error.to_string()))?;
    artifact(&output).map_err(|error| invalid("missing_artifact", error.to_string()))
}
