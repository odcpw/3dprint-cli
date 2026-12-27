use threedp_rs::sim_engine::self_test;

#[test]
fn native_physics_self_test_covers_all_links_and_synthetic_prints() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let result = self_test::run(root);
    assert_eq!(result["checks"], 30, "{result}");
    assert_eq!(result["failed"], serde_json::json!([]), "{result}");
}
