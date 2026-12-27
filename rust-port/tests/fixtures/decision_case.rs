use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use threedp_rs::{evidence, jobs, status};

pub struct Case {
    pub root: PathBuf,
    pub spec: Value,
    pub candidate: Value,
    pub review: Value,
    pub recipe: Value,
    pub image: Value,
}

fn save(path: &Path, value: &Value) -> Value {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    serde_json::to_value(evidence::artifact(path).unwrap()).unwrap()
}

fn bytes(path: &Path, value: &[u8]) -> Value {
    fs::write(path, value).unwrap();
    serde_json::to_value(evidence::artifact(path).unwrap()).unwrap()
}

fn recipe(image: &Value) -> Value {
    let materials = [
        ("pink", "#FFC0CB"),
        ("purple", "#833BCC"),
        ("white", "#FFFFFF"),
        ("black", "#000000"),
        ("glow", "#DAFF80"),
    ];
    json!({"schema":"3dp/recipe/1","name":"example",
        "references":[{"name":"front","direction":"-Y","image":image}],
        "size":{"height_mm":20,"tolerance_mm":0.5},
        "construction":{"kind":"solid","components":"preserve","cavities":"preserve","openings":"preserve"},
        "materials":materials.iter().map(|(name,colour)|json!({"name":name,"display_rgb":colour})).collect::<Vec<_>>(),
        "regions":[],"protected_features":[{"name":"outline","kind":"geometry","intent":"Preserve the supplied silhouette"}],
        "bed":{"floor_cut_mm":0},
        "repair":{"dilation_mm":0,"smooth_mm":0,"pitch_mm":0.25,"closing_steps":0,"remesh_mm":null,"rescale_input":false},
        "text":[],"process":{"nozzle_mm":0.4,"printer_profile":image,"process_profile":image},
        "filaments":materials.iter().map(|(name,_)|(name.to_string(),image.clone())).collect::<serde_json::Map<_,_>>(),
        "output":{"mode":"white","filament":"white"},
        "budgets":{"max_iterations":3,"max_generations":1,"timeout_s":1800,"memory_gib":8,"disk_gib":10}})
}

pub fn prepare(root: &Path) -> Case {
    fs::create_dir_all(root).unwrap();
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mesh = bytes(&root.join("1-mesh"), b"controlled geometry");
    let image = bytes(&root.join("2-image"), b"controlled reference");
    let recipe = save(&root.join("3-recipe"), &recipe(&image));
    let spec = json!({"schema":"3dp/job/1","height_mm":20,"references":{"front":image}});
    let job_spec = save(&root.join("job.json"), &spec);
    let mut candidate = json!({"id":"0001-import","mesh":mesh,"checks_passed":true});
    for name in ["inspection", "export_check"] {
        candidate[name] = save(
            &root.join(format!("4-{name}")),
            &json!({
                "source_sha256":mesh["sha256"],"ok":true,"gates":{"required":true},
                "intersections":{"status":"clear","complete":true}
            }),
        );
    }
    candidate["check_dependencies"] =
        jobs::bind(&status::check_inputs(&candidate, &spec["height_mm"]).unwrap()).unwrap();
    let renderer =
        evidence::digest(&repo.join("kernel/blender/render-views.py")).unwrap();
    let render = json!({"key":[mesh["sha256"],"single",renderer],"images":{"front":image},
        "cameras":save(&root.join("5-camera"), &json!({})),
        "sidecar":save(&root.join("6-sidecar"), &json!({}))});
    let implementation = [
        "rust-port/src/review_build.rs",
        "rust-port/src/comparison.rs",
        "kernel/blender/render-views.py",
    ]
    .iter()
    .map(|path| serde_json::to_value(evidence::artifact(&repo.join(path)).unwrap()).unwrap())
    .collect::<Vec<_>>();
    let review_inputs = json!({"candidate_id":candidate["id"],"geometry":mesh,"before":mesh,
        "checks":{"inspection":candidate["inspection"],"export_check":candidate["export_check"],
            "check_dependencies":candidate["check_dependencies"]},
        "colours":null,"references":spec["references"],
        "renders":[{"key":render["key"],"cameras":render["cameras"],
            "sidecar":render["sidecar"],"images":render["images"]}],"implementation":implementation});
    let review = json!({"attempt":"0002-review","page":bytes(&root.join("7-page"), b"review page"),
        "review_candidate_id":candidate["id"],"review_geometry":mesh,"review_before":mesh,
        "renders":[render],"review_dependencies":jobs::bind(&review_inputs).unwrap()});
    for (attempt, command, extra) in [
        ("0001-import", "import", json!({"candidate":candidate})),
        (
            "0002-review",
            "review",
            json!({"page":review["page"],
            "review_candidate_id":review["review_candidate_id"],"review_geometry":review["review_geometry"],
            "review_before":review["review_before"],"renders":review["renders"],
            "review_dependencies":review["review_dependencies"]}),
        ),
    ] {
        let dir = root.join("attempts").join(attempt);
        fs::create_dir_all(&dir).unwrap();
        let mut record = json!({"schema":"3dp/attempt/1","attempt":attempt,"command":command,
            "parameters":{},"ok":true,"state":"completed","job_spec":job_spec});
        record
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        save(&dir.join("result.json"), &record);
    }
    Case {
        root: root.to_path_buf(),
        spec,
        candidate,
        review,
        recipe,
        image,
    }
}

impl Case {
    pub fn request(&self, verdict: &str, feature: &str) -> Value {
        json!({"schema":"3dp/review-decision/1","scope":"shape","verdict":verdict,
            "reviewer":"unit-test","reason":"Explicit fixture decision","recipe":self.recipe,
            "review_attempt":"0002-review","features":{"outline":feature},"exceptions":[]})
    }

    pub fn save_request(&self, name: &str, verdict: &str, feature: &str) -> Value {
        save(
            &self.root.join(format!("{name}-request.json")),
            &self.request(verdict, feature),
        )
    }
}
