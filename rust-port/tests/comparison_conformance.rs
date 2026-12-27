use image::{ImageBuffer, Luma, Rgba, RgbaImage};
use serde_json::{Value, json};
use std::{fs, path::Path};
use threedp_rs::{comparison, evidence};

#[test]
fn silhouette_and_semantic_boundary_have_separate_metrics() {
    let width = 32;
    let height = 32;
    let mut a = vec![0u8; width * height];
    let mut b = vec![0u8; width * height];
    let mut mask = vec![false; width * height];
    for y in 4..28 {
        for x in 4..28 {
            let index = y * width + x;
            mask[index] = true;
            a[index] = if x >= 16 { 2 } else { 1 };
            b[index] = if x >= 18 { 2 } else { 1 };
        }
    }
    let measured = comparison::region_metrics(&a, &b, &mask, &mask, width, height);
    assert_eq!(measured["state"], "applicable");
    assert!(
        measured["regions"]["1"]["iou_on_shared_foreground"]
            .as_f64()
            .unwrap()
            < 1.0
    );
    assert!(
        measured["regions"]["1"]["boundary_mean_distance_pixels"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    a.fill(0);
    assert_eq!(
        comparison::region_metrics(&a, &b, &mask, &mask, width, height)["state"],
        "unknown"
    );
}

#[test]
fn report_reads_bound_gray_labels_and_writes_missing_view_names() {
    let root = std::env::temp_dir().join(format!("3dp-comparison-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let mut visual = RgbaImage::new(32, 32);
    let mut a: ImageBuffer<Luma<u8>, Vec<u8>> = ImageBuffer::new(32, 32);
    let mut b = a.clone();
    for y in 4..28 {
        for x in 4..28 {
            visual.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            a.put_pixel(x, y, Luma([if x >= 16 { 2 } else { 1 }]));
            b.put_pixel(x, y, Luma([if x >= 18 { 2 } else { 1 }]));
        }
    }
    visual.save(root.join("visual.png")).unwrap();
    a.save(root.join("a.png")).unwrap();
    b.save(root.join("b.png")).unwrap();
    let item =
        |name: &str| serde_json::to_value(evidence::artifact(&root.join(name)).unwrap()).unwrap();
    let visual_ref = item("visual.png");
    let state = json!({"matrix_world":[[1,0,0,0],[0,1,0,0],[0,0,1,0],[0,0,0,1]],"type":"ORTHO","direction":[0,-1,0],"ortho_scale":10,"lens":50,"sensor_width":36,"sensor_height":24,"clip_start":0.1,"clip_end":100});
    let sidecar = json!({"views":[{"view":"front","file":visual_ref["path"],"sha256":visual_ref["sha256"]}],"cameras":{"schema":"3dp/cameras/1","frame":"blender-z-up","units":"mm","image_size":[32,32],"pixel_aspect":[1,1],"views":{"front":state}}});
    evidence::write_json(&root.join("sidecar.json"), &sidecar).unwrap();
    let spec = json!({"schema":"3dp/comparison/1","views":["front","back"],"reference":{"front":visual_ref},"candidate":{"front":item("visual.png")},"reference_render":item("sidecar.json"),"candidate_render":item("sidecar.json"),"labels":{"front":{"reference":item("a.png"),"candidate":item("b.png")}},"crops":{"front":[{"name":"detail","box":[4,4,28,28]}]}});
    let manifest = root.join("input.json");
    evidence::write_json(&manifest, &spec).unwrap();
    let result = comparison::report(&manifest, &root.join("out")).unwrap();
    let measured: Value =
        serde_json::from_slice(&fs::read(result["metrics"]["path"].as_str().unwrap()).unwrap())
            .unwrap();
    assert_eq!(measured["missing_views"], json!(["back"]));
    assert_eq!(measured["views"]["front"]["shape"]["state"], "applicable");
    assert_eq!(measured["views"]["front"]["colour"]["state"], "applicable");
    assert!(
        measured["views"]["front"]["colour"]["regions"]["1"]["boundary_mean_distance_pixels"]
            .as_f64()
            .unwrap()
            > 0.0
    );
    assert_eq!(
        measured["views"]["front"]["crops"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        fs::read_to_string(root.join("out/review.html"))
            .unwrap()
            .contains("Missing views: back")
    );
    assert!(Path::new(result["page"]["path"].as_str().unwrap()).is_file());
    fs::remove_dir_all(root).unwrap();
}
