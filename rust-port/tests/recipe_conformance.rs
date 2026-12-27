use serde_json::{Value, json};
use std::fs;
use std::process::Command;
use threedp_rs::{evidence, recipe};

fn example(asset: &Value) -> Value {
    json!({
        "schema":"3dp/recipe/1","name":"example",
        "references":[{"name":"front","direction":"-Y","image":asset}],
        "size":{"height_mm":100,"tolerance_mm":0.5},
        "construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":[
            {"name":"pink","display_rgb":"#FFC0CB"},
            {"name":"purple","display_rgb":"#833BCC"},
            {"name":"white","display_rgb":"#FFFFFF"},
            {"name":"black","display_rgb":"#000000"},
            {"name":"glow","display_rgb":"#DAFF80"}
        ],
        "regions":[{"name":"front_band","material":"pink","intent":"Front surface; select after reconstruction"}],
        "protected_features":[{"name":"outline","kind":"geometry","intent":"Preserve the supplied silhouette"}],
        "bed":{"floor_cut_mm":0},
        "repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.25,"closing_steps":0,"remesh_mm":null,"rescale_input":false},
        "text":[],"process":{"nozzle_mm":0.4,"printer_profile":asset,"process_profile":asset},
        "filaments":{"pink":asset,"purple":asset,"white":asset,"black":asset,"glow":asset},
        "output":{"mode":"white","filament":"white"},
        "budgets":{"max_iterations":3,"max_generations":1,"timeout_s":1800,"memory_gib":8,"disk_gib":10}
    })
}

#[test]
fn recipe_intent_and_refusals_keep_fixed_contract() {
    let root = std::env::temp_dir().join(format!("3dp-rs-recipe-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let asset_path = root.join("asset.json");
    fs::write(&asset_path, b"{}\n").unwrap();
    let asset = evidence::artifact(&asset_path).unwrap();
    let base = example(&json!(asset));
    let recipe_path = root.join("recipe.json");
    let mut cases = vec![
        ("valid", base.clone(), None),
        (
            "missing_kind",
            {
                let mut v = base.clone();
                v["construction"].as_object_mut().unwrap().remove("kind");
                v
            },
            Some("$.construction.kind"),
        ),
        (
            "invalid_view",
            {
                let mut v = base.clone();
                v["references"][0]["direction"] = json!("up-ish");
                v
            },
            Some("$.references[0].direction"),
        ),
        (
            "remesh_without_fill",
            {
                let mut v = base.clone();
                v["repair"]["remesh_mm"] = json!(0.2);
                v
            },
            Some("$.repair.remesh_mm"),
        ),
        (
            "mapped",
            {
                let mut v = base.clone();
                v["output"] = json!({"mode":"mapped","material_to_filament":{"pink":"pink","purple":"purple","white":"white","black":"black","glow":"glow"}});
                v
            },
            None,
        ),
        (
            "relative_asset",
            {
                let mut v = base.clone();
                v["references"][0]["image"]["path"] = json!("asset.json");
                v
            },
            None,
        ),
    ];
    let mut with_text = base.clone();
    with_text["text"] = json!([{"name":"nameplate","content":"Example","font":asset,"material":"white","placement":{"region":"front_band","height_mm":8,"relief_mm":1,"offset_mm":[0,0,0]}}]);
    cases.push(("text", with_text, None));
    for (name, document, expected_field) in cases {
        fs::write(&recipe_path, serde_json::to_vec(&document).unwrap()).unwrap();
        let actual = recipe::validate(&document, &root);
        if let Some(field) = expected_field {
            let error = actual.unwrap_err();
            assert_eq!(error.field.as_deref(), Some(field), "{name}");
            assert_eq!(error.code, "invalid_recipe", "{name}");
            assert_eq!(error.exit_code, 2, "{name}");
        } else {
            let value = actual.unwrap();
            assert_eq!(value["schema"], "3dp/recipe/1", "{name}");
            assert_eq!(value["materials"].as_array().unwrap().len(), 5, "{name}");
            assert_eq!(value["references"][0]["image"], json!(asset), "{name}");
            assert_eq!(value["construction"]["kind"], "solid", "{name}");
            assert_eq!(value["repair"]["pitch_mm"], 0.25, "{name}");
            match name {
                "mapped" => assert_eq!(
                    value["output"]["material_to_filament"]
                        .as_object()
                        .unwrap()
                        .len(),
                    5
                ),
                "text" => assert_eq!(value["text"][0]["content"], "Example"),
                _ => assert_eq!(value["output"]["mode"], "white"),
            }
            assert_eq!(recipe::repair_arguments(&value).floor_mm, 0.0, "{name}");
        }
    }
    fs::write(&recipe_path, serde_json::to_vec(&base).unwrap()).unwrap();
    let (normalized, binding) = recipe::load(&recipe_path).unwrap();
    assert_eq!(normalized, recipe::validate(&base, &root).unwrap());
    assert_eq!(binding, evidence::artifact(&recipe_path).unwrap());
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["recipe-validate", recipe_path.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["command"], "recipe-validate");
    assert_eq!(envelope["recipe"], normalized);
    assert_eq!(envelope["source"], json!(binding));
    assert_eq!(envelope["ok"], true);
    let mut invalid = base.clone();
    invalid["construction"]
        .as_object_mut()
        .unwrap()
        .remove("kind");
    fs::write(&recipe_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["recipe-validate", recipe_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["error"]["field"], "$.construction.kind");
    assert_eq!(envelope["error"]["code"], "invalid_recipe");
    fs::remove_dir_all(root).unwrap();
}
