use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use threedp_rs::foundation;

const HEADER: &str = "G90\nM83\nT0\nG92 E0\n; support_top_z_distance = 0.2\n";

#[test]
fn opt_in_retained_gcode_regressions() {
    let Ok(cases) = std::env::var("THREEDP_REGRESSION_GCODES") else {
        return;
    };
    let cases: Value = serde_json::from_str(&cases).unwrap();
    let cases = cases
        .as_array()
        .filter(|items| !items.is_empty())
        .expect("nonempty retained cases");
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for case in cases {
        let path = Path::new(case["path"].as_str().unwrap());
        assert!(path.is_file());
        let report = foundation::audit(
            path,
            &repo.join("rust-port/src/foundation.rs"),
            &repo.join("profiles/thresholds-default.toml"),
        )
        .unwrap();
        assert_eq!(
            report["complete"],
            true,
            "{}: {}",
            path.display(),
            report["issues"]
        );
        assert_eq!(report["gcode"]["sha256"], case["sha256"]);
        assert_eq!(report["last_layer_checked"], case["last_layer"]);
        assert_eq!(report["status"], case["status"]);
        let found: std::collections::HashSet<u64> = report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["layer"].as_u64())
            .collect();
        for layer in case["finding_layers"].as_array().unwrap() {
            assert!(
                found.contains(&layer.as_u64().unwrap()),
                "missing layer {layer} in {}",
                path.display()
            );
        }
    }
}

fn layer(z: f64, role: &str, height: f64, x: f64, length: f64) -> String {
    format!(
        "; CHANGE_LAYER\n; LAYER_HEIGHT: {height}\n; LINE_WIDTH: 0.4\nG1 X{x} Y0 Z{z}\n; FEATURE: {role}\nG1 X{} Y0 E.1\n",
        x + length
    )
}

fn check_case(name: &str, code: &str) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-foundation-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("part.gcode");
    fs::write(&path, format!("{HEADER}{code}")).unwrap();
    let actual = foundation::audit(
        &path,
        &repo.join("rust-port/src/foundation.rs"),
        &repo.join("profiles/thresholds-default.toml"),
    )
    .unwrap();
    let expected = match name {
        "stacked" => json!(["pass", true, 3, 3, 0, 0, 2, 0]),
        "floating" => json!(["failed", true, 2, 2, 1, 0, 0, 0]),
        "beside" => json!(["failed", true, 3, 1, 1, 0, 1, 0]),
        "supported" | "rounded-gap" => json!(["pass", true, 3, 1, 0, 0, 2, 1]),
        "unsupported-model" => json!(["failed", true, 2, 2, 1, 0, 0, 0]),
        "high-first" => json!(["failed", true, 1, 1, 1, 0, 0, 0]),
        "missing-width" | "missing-layer" | "nonplanar" => {
            json!(["unchecked", false, 0, 0, 0, 0, 0, 0])
        }
        "unknown-command" => json!(["unchecked", false, 1, 1, 0, 1, 0, 0]),
        "unknown-role" => json!(["unchecked", false, 0, 0, 0, 1, 0, 0]),
        "long-line" => json!(["pass", true, 2, 2, 0, 0, 1, 0]),
        "arc" => json!(["pass", true, 1, 12, 0, 0, 0, 0]),
        "late-islands" => json!(["failed", true, 60, 132, 2, 0, 59, 0]),
        "supported-island" => json!(["pass", true, 60, 94, 0, 0, 117, 1]),
        _ => panic!("unrecorded fixture: {name}"),
    };
    let observed = json!([
        actual["status"],
        actual["complete"],
        actual["layers_checked"],
        actual["model_segments"],
        actual["unsupported_component_count"],
        actual["parser_issue_count"],
        actual["contact_geometry"]["anchor_witnesses"],
        actual["contact_geometry"]["support_to_model_witnesses"]
    ]);
    assert_eq!(observed, expected, "{name}");
    assert_eq!(actual["schema"], "3dp/model-island-audit/1", "{name}");
    assert_eq!(
        actual["findings"].as_array().unwrap().len(),
        actual["unsupported_component_count"].as_u64().unwrap() as usize,
        "{name}"
    );
    assert_eq!(
        actual["physical_risks"]["removal_access"], "unreviewed",
        "{name}"
    );
    assert_eq!(
        foundation::gate_row(&actual)["ok"],
        actual["status"] == "pass" && actual["complete"] == true,
        "{name}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn model_island_cases_match_fixed_foundation_results() {
    let base = layer(0.2, "Outer wall", 0.2, 0.0, 2.0);
    let cases = [
        (
            "stacked",
            format!(
                "{base}{}{}",
                layer(0.4, "Outer wall", 0.2, 0.0, 2.0),
                layer(0.6, "Outer wall", 0.2, 0.0, 2.0)
            ),
        ),
        (
            "floating",
            format!("{base}{}", layer(1.4, "Outer wall", 0.2, 10.0, 2.0)),
        ),
        (
            "beside",
            format!(
                "{}{}{}",
                layer(0.2, "Support", 0.2, 0.0, 2.0),
                layer(0.4, "Support", 0.2, 0.0, 2.0),
                layer(0.8, "Outer wall", 0.2, 4.0, 2.0)
            ),
        ),
        (
            "supported",
            format!(
                "{}{}{}",
                layer(0.2, "Support", 0.2, 0.0, 2.0),
                layer(0.4, "Support", 0.2, 0.0, 2.0),
                layer(0.8, "Outer wall", 0.2, 0.0, 2.0)
            ),
        ),
        (
            "rounded-gap",
            format!(
                "{}{}{}",
                layer(0.2, "Support", 0.2, 0.0, 2.0),
                layer(0.32, "Support", 0.12, 0.0, 2.0),
                layer(0.68, "Outer wall", 0.12, 0.0, 2.0)
            ),
        ),
        (
            "unsupported-model",
            format!("{base}{}", layer(0.6, "Outer wall", 0.2, 0.0, 2.0)),
        ),
        ("high-first", layer(2.0, "Outer wall", 0.2, 0.0, 2.0)),
        ("missing-width", base.replace("; LINE_WIDTH: 0.4\n", "")),
        ("unknown-command", format!("{base}G999\n")),
        ("unknown-role", base.replace("Outer wall", "Mystery")),
        ("missing-layer", base.replace("; CHANGE_LAYER\n", "")),
        (
            "nonplanar",
            base.replace("G1 X2 Y0 E.1", "G1 X2 Y0 Z.4 E.1"),
        ),
        (
            "long-line",
            format!(
                "{}{}",
                layer(0.2, "Outer wall", 0.2, 0.0, 100.0),
                layer(0.4, "Outer wall", 0.2, 1.0, 0.3)
            ),
        ),
        ("arc", base.replace("G1 X2 Y0 E.1", "G3 X2 Y0 I1 J0 E.1")),
    ];
    for (name, code) in cases {
        check_case(name, &code);
    }
    let mut late_islands = String::new();
    let mut supported_island = String::new();
    for n in 1..=60 {
        let z = n as f64 * 0.2;
        late_islands.push_str(&layer(z, "Outer wall", 0.2, 0.0, 2.0));
        for (first, x) in [(23, 10), (27, 20)] {
            if n >= first {
                late_islands.push_str(&format!("G1 X{x} Y0\nG1 X{} Y0 E.1\n", x + 2));
            }
        }
        supported_island.push_str(&layer(z, "Outer wall", 0.2, 0.0, 2.0));
        if n <= 25 {
            supported_island.push_str("; FEATURE: Support\nG1 X10 Y0\nG1 X12 Y0 E.1\n");
        } else if n >= 27 {
            supported_island.push_str("G1 X10 Y0\nG1 X12 Y0 E.1\n");
        }
    }
    check_case("late-islands", &late_islands);
    check_case("supported-island", &supported_island);
}

#[test]
fn slicer_warnings_classify_support_warning() {
    let root = std::env::temp_dir().join(format!("3dp-rs-warnings-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("slicer.log");
    fs::write(&path,"[time] [thread] [warning] cli mode\n[time] [thread] [warning] Influence area could not be increased! at layer: 24\n").unwrap();
    let actual = foundation::slicer_warnings(&path, "").unwrap();
    assert_eq!(
        actual,
        json!({
            "summary_warning":"","log_available":true,"log_warning_count":2,
            "support_warning_count":1,"log_warnings":[
                {"line":1,"message":"cli mode","support_related":false},
                {"line":2,"message":"Influence area could not be increased! at layer: 24","support_related":true}
            ],"truncated":false
        })
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn support_assessment_cli_keeps_removal_review_separate() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-rs-assess-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let gcode = root.join("part.gcode");
    fs::write(
        &gcode,
        format!("{HEADER}{}", layer(0.2, "Outer wall", 0.2, 0.0, 2.0)),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_threedp-rs"))
        .args(["assess", "support"])
        .arg(&gcode)
        .current_dir(repo)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let actual: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(actual["foundation"]["status"], "pass");
    assert_eq!(actual["foundation"]["unsupported_component_count"], 0);
    assert_eq!(actual["removal"]["state"], "unreviewed");
    assert_eq!(actual["removal"]["checks"][0]["state"], "unmeasured");
    assert_eq!(actual["ok"], false);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn retained_slicer_gcode_audit_matches_fixed_counts() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (name, layers, segments, anchors, bridges, bridge_length) in [
        ("run-qidi", 62, 2943, 62, 112, 25.052793257439383),
        ("run-cube", 62, 3059, 63, 112, 25.052793257439383),
        ("big-qidi", 25, 13405, 27, 928, 208.90338479306646),
    ] {
        let path = repo.join(format!(
            "assets/slicer-tests/{name}/plate_1.gcode"
        ));
        assert!(path.is_file(), "missing retained G-code: {name}");
        let actual = foundation::audit(
            &path,
            &repo.join("rust-port/src/foundation.rs"),
            &repo.join("profiles/thresholds-default.toml"),
        )
        .unwrap();
        assert_eq!(actual["status"], "pass", "{name}");
        assert_eq!(actual["complete"], true, "{name}");
        assert_eq!(actual["layers_checked"], layers, "{name}");
        assert_eq!(actual["model_segments"], segments, "{name}");
        assert_eq!(
            actual["contact_geometry"]["anchor_witnesses"], anchors,
            "{name}"
        );
        assert_eq!(actual["bridge_geometry"]["paths"], bridges, "{name}");
        assert!(
            (actual["bridge_geometry"]["longest_path_mm"]
                .as_f64()
                .unwrap()
                - bridge_length)
                .abs()
                < 1e-9,
            "{name}"
        );
        assert_eq!(actual["unsupported_component_count"], 0, "{name}");
        assert_eq!(actual["parser_issue_count"], 0, "{name}");
    }
}

#[test]
fn regional_returns_keep_prior_foundations_but_not_future_material() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let root = std::env::temp_dir().join(format!("3dp-regional-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    for (name, base_first, return_x, expected) in [
        ("anchored-return", true, 0.0, "pass"),
        ("floating-return", true, 5.0, "failed"),
        ("future-base-is-not-foundation", false, 0.0, "failed"),
    ] {
        let mut code = HEADER.to_owned();
        if base_first { code += &layer(0.2, "Outer wall", 0.2, 0.0, 2.0); }
        for n in 1..=20 { code += &layer(n as f64 * 0.2, "Outer wall", 0.2, 20.0, 2.0); }
        code += &layer(0.4, "Outer wall", 0.2, return_x, 2.0);
        if !base_first { code += &layer(0.2, "Outer wall", 0.2, 0.0, 2.0); }
        let file = root.join(format!("{name}.gcode"));
        fs::write(&file, code).unwrap();
        let report = foundation::audit(&file, &repo.join("rust-port/src/foundation.rs"),
            &repo.join("profiles/thresholds-default.toml")).unwrap();
        assert_eq!(report["complete"], true, "{name}: {report}");
        assert_eq!(report["status"], expected, "{name}: {report}");
        assert_eq!(report["retained_history_mode"], "chronological_full");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn perimeter_turns_need_local_bearings_even_on_a_rooted_wall() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dir = std::env::temp_dir().join(format!("3dp-turn-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let gcode = dir.join("wall.gcode");
    // The tool doubles back after advancing through several short commands.
    // The entire upper perimeter is connected to the left abutment.
    let lip = "G1 X3 E.1\nG1 X4 E.1\nG1 X5.2 E.1\nG1 X4 Y.06 E.1\nG1 X1 Y.15 E.1\n";
    let base = layer(0.2, "Outer wall", 0.2, 0.0, 2.);
    for (extra, wall, should_block) in [
        ("", lip, true),
        ("", "G1 X5.2 E.1\n", true),
        ("G1 X4.9\nG1 X6 E.1\n", "G1 X3 E.1\nG1 X5.2 E.1\n", false),
        // Opposite edges spanning an opening, with a 0.06 mm seam gap.
        ("G1 X8\nG1 X10 E.1\n", "G1 X5\nG1 X8 E.1\nG1 X8 Y.2 E.1\nG1 X2 Y.2 E.1\nG1 X2 Y0 E.1\nG1 X4.94 E.1\n", false),
        ("G1 X5.2 E.1\n", lip, false),
        ("", "G1 X2.2 E.1\n", false),
    ] {
        let second = layer(0.4, "Outer wall", 0.2, 0., 2.);
        fs::write(&gcode, format!("{HEADER}{base}{extra}{second}{wall}")).unwrap();
        let report = foundation::audit(
            &gcode,
            &repo.join("rust-port/src/foundation.rs"),
            &repo.join("profiles/thresholds-default.toml"),
        )
        .unwrap();
        assert_eq!(report["complete"], true);
        assert_eq!(report["unsupported_component_count"], 0);
        assert_eq!(foundation::gate_row(&report)["ok"], !should_block, "{report}");
        if should_block {
            let f = &report["findings"][0];
            assert_eq!(f["kind"], "unsupported_wall");
            assert_eq!(f["layer"], 2);
            assert_eq!(f["tip_xy_mm"][0], 5.2);
            assert!(f["departure_mm"].as_f64().unwrap() > 2.5);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
