use serde_json::{Value, json};
use threedp_rs::{evidence, simulation::profiles};

fn write(dir: &std::path::Path, name: &str, data: &[u8]) -> Value {
    let path = dir.join(name);
    std::fs::write(&path, data).unwrap();
    serde_json::to_value(evidence::artifact(&path).unwrap()).unwrap()
}

#[test]
fn hash_bound_material_profile_applies_only_to_matching_spool() {
    let dir = std::env::temp_dir().join(format!("3dp-profile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let photo = write(&dir, "photo.jpg", b"binary reference bytes");
    let profile = json!({"schema":"3dp/sim-profile/1","kind":"material",
        "scope":{"material":"pla","spool":"spool-1"},
        "parameters":{"material.expansion.cte_x_per_k":0.00011},
        "evidence":[photo]});
    let reference = write(
        &dir,
        "profile.json",
        serde_json::to_vec(&profile).unwrap().as_slice(),
    );
    let model = json!({"material":{"expansion":{"cte_per_k":0.00008}},
        "_sources":{"model":{"sha256":"fixture"}},"calibrated":true});
    let context = json!({"printer":"qidi-q2","nozzle_mm":0.4,"material":"pla","spool":"spool-1",
        "physics_profiles":[reference]});
    let mut applied = model.clone();
    profiles::apply(&mut applied, &context).unwrap();
    assert_eq!(
        applied["material"]["expansion"]["cte_x_per_k"],
        json!(0.00011)
    );
    assert_eq!(applied["calibrated"], false);
    assert_eq!(
        applied["_validation"]["reasons"][0],
        "profile_inputs_require_feature_validation"
    );
    let mut wrong = context.clone();
    wrong["spool"] = json!("spool-2");
    assert_eq!(
        profiles::apply(&mut model.clone(), &wrong)
            .unwrap_err()
            .code,
        "physics_profile_scope"
    );
    std::fs::write(dir.join("profile.json"), b"changed").unwrap();
    assert_eq!(
        profiles::apply(&mut model.clone(), &context)
            .unwrap_err()
            .code,
        "artifact_changed"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn profiles_reject_parameters_from_wrong_domain() {
    let dir = std::env::temp_dir().join(format!("3dp-profile-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let profile = json!({"schema":"3dp/sim-profile/1","kind":"plate",
        "scope":{"printer":"qidi-q2","plate":"pei"},
        "parameters":{"material.expansion.cte_per_k":0.00011}});
    let reference = write(
        &dir,
        "profile.json",
        serde_json::to_vec(&profile).unwrap().as_slice(),
    );
    let context = json!({"printer":"qidi-q2","plate":"pei","physics_profiles":[reference]});
    let mut model = json!({"material":{"expansion":{"cte_per_k":0.00008}}});
    assert_eq!(
        profiles::apply(&mut model, &context).unwrap_err().code,
        "physics_profile_domain"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
