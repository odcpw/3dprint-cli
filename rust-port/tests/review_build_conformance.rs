#[cfg(target_os = "linux")]
mod live_review {
    use serde_json::{Value, json};
    use std::fs;
    use std::path::Path;
    use threedp_rs::{evidence, review_build};
    #[test]
    fn real_blender_review_keeps_registered_comparison_and_saved_page() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let before_path = repo.join("plugin/skills/_shared/examples/docs/assets/cube20x20x10.stl");
        let candidate_path =
            repo.join("plugin/skills/_shared/examples/docs/assets/cube20x20x10.stl");
        let before_ref = serde_json::to_value(evidence::artifact(&before_path).unwrap()).unwrap();
        let candidate_ref =
            serde_json::to_value(evidence::artifact(&candidate_path).unwrap()).unwrap();
        let spec = json!({"references":{},"height_mm":20.0});
        let before = json!({"id":"before","mesh":before_ref});
        let candidate = json!({"id":"current","mesh":candidate_ref,"summary":{"checks":{"bbox_mm":[20,20,10]}},"checks_passed":true});
        let root = std::env::temp_dir().join(format!("3dp-rs-review-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let rust_dir = root.join("rust");
        fs::create_dir(&rust_dir).unwrap();
        let result = review_build::build(&spec, &candidate, &before, &rust_dir, &[], None).unwrap();
        assert_eq!(result["renders"].as_array().unwrap().len(), 2);
        assert_eq!(result["renders"][0]["key"][7], "mm");
        assert_eq!(
            result["comparison"]["metrics"]["path"],
            json!(rust_dir.join("comparison/metrics.json"))
        );
        let metrics: Value =
            serde_json::from_slice(&fs::read(rust_dir.join("comparison/metrics.json")).unwrap())
                .unwrap();
        assert_eq!(metrics["schema"], "3dp/comparison-result/1");
        assert_eq!(metrics["views"]["front"]["registered"], true);
        assert_eq!(metrics["views"]["front"]["shape"]["state"], "applicable");
        assert_eq!(metrics["views"]["front"]["shape"]["silhouette_iou"], 1.0);
        assert!(
            fs::read_to_string(rust_dir.join("review.html"))
                .unwrap()
                .contains("Fixed-camera overlays")
        );
        for view in ["front", "back", "left", "right", "three_quarter"] {
            assert_eq!(metrics["views"][view]["registered"], true);
            assert_eq!(metrics["views"][view]["shape"]["state"], "applicable");
        }
        assert_eq!(result["review_candidate_id"], "current");
        assert_eq!(result["review_before"], before["mesh"]);
        fs::remove_dir_all(root).unwrap();
    }
}
