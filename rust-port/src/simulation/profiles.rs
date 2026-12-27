//! Hash-bound machine, material and plate physics inputs.

use super::{SimFailure, study};
use serde_json::{Value, json};

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> SimFailure {
    SimFailure::new(code, message, exit_code)
}

fn verify_reference(reference: &Value) -> Result<std::path::PathBuf, SimFailure> {
    let item: crate::evidence::Artifact =
        serde_json::from_value(reference.clone()).map_err(|_| {
            fail(
                "missing_artifact",
                "Expected a file path and sha256 reference.",
                2,
            )
        })?;
    crate::evidence::verify(&item).map_err(|_| {
        fail(
            "artifact_changed",
            format!("Artifact changed: {}", item.path.display()),
            5,
        )
    })
}

pub fn apply(model: &mut Value, context: &Value) -> Result<(), SimFailure> {
    let refs = context["physics_profiles"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut actual = study::identity(context);
    actual["plate"] = if context["plate"].is_object() {
        context["plate"]["id"].clone()
    } else {
        context["plate"].clone()
    };
    for reference in &refs {
        let path = verify_reference(reference)?;
        let raw = std::fs::read(path).map_err(|e| fail("missing_artifact", e.to_string(), 2))?;
        let profile: Value = serde_json::from_slice(&raw)
            .map_err(|e| fail("invalid_physics_profile", e.to_string(), 2))?;
        let kind = profile["kind"].as_str().unwrap_or("");
        let (domains, scopes): (&[&str], &[&str]) = match kind {
            "machine" => (
                &["machine.", "motion.", "extrusion.", "nozzle.", "hotend."],
                &["printer", "nozzle_mm"],
            ),
            "material" => (
                &["material.", "deposition.strand_swell"],
                &["material", "spool"],
            ),
            "plate" => (
                &["machine.bed_", "deposition.bed_z_offset_mm"],
                &["printer", "plate"],
            ),
            _ => {
                return Err(fail(
                    "invalid_physics_profile",
                    "Use a machine, material or plate profile with schema 3dp/sim-profile/1.",
                    2,
                ));
            }
        };
        if profile["schema"] != "3dp/sim-profile/1" {
            return Err(fail(
                "invalid_physics_profile",
                "Use a machine, material or plate profile with schema 3dp/sim-profile/1.",
                2,
            ));
        }
        if scopes
            .iter()
            .any(|key| profile["scope"][*key].is_null() || profile["scope"][*key] != actual[*key])
        {
            return Err(fail(
                "physics_profile_scope",
                "Profile does not match this printer/nozzle/spool/plate context.",
                1,
            ));
        }
        if let Some(params) = profile["parameters"].as_object() {
            for (key, value) in params {
                if !domains.iter().any(|prefix| key.starts_with(prefix)) {
                    return Err(fail(
                        "physics_profile_domain",
                        format!("Parameter belongs to a different physical domain: {key}"),
                        2,
                    ));
                }
                if matches!(
                    key.as_str(),
                    "material.expansion.cte_x_per_k"
                        | "material.expansion.cte_y_per_k"
                        | "material.expansion.cte_z_per_k"
                ) {
                    let leaf = key.rsplit('.').next().unwrap();
                    if model["material"]["expansion"].get(leaf).is_none() {
                        let fallback = model["material"]["expansion"]["cte_per_k"].clone();
                        model["material"]["expansion"][leaf] = fallback;
                    }
                }
                study::get(model, key)?;
                let n = value
                    .as_f64()
                    .ok_or_else(|| fail("invalid_argument", format!("{key} must be finite."), 2))?;
                if !n.is_finite() {
                    return Err(fail(
                        "invalid_argument",
                        format!("{key} must be finite."),
                        2,
                    ));
                }
                study::put(model, key, json!(n))?;
            }
        }
        if let Some(evidence) = profile["evidence"].as_array() {
            for item in evidence {
                let _ = verify_reference(item)?;
            }
        }
    }
    if !refs.is_empty() {
        model["_sources"]["physics_profiles"] = json!(refs);
        model["calibrated"] = json!(false);
        model["_validation"] =
            json!({"validated":false,"reasons":["profile_inputs_require_feature_validation"]});
    }
    Ok(())
}
