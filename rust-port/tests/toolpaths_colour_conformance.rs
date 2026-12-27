use serde_json::json;
use std::fs;
use std::path::Path;
use threedp_rs::{colour, evidence};

#[test]
fn colour_scan_preserves_fixed_motion_and_refusal_cases() {
    let temp = std::env::temp_dir().join(format!("3dp-rs-colour-corpus-{}", std::process::id()));
    fs::create_dir_all(&temp).unwrap();
    let header = "G90\nM83\nT0\nG92 E0\n; FEATURE: Outer wall\nG1 X0 Y0 Z0.2\n";
    let cases = [
        (
            "simple",
            "G1 X2 Y0 E.1\nPAUSE\nG1 X0 Y0 Z.4\nG1 X2 Y0 E.1\n",
        ),
        ("absolute_e", "M82\nG1 X2 E0.1\nM600\nG1 Z.4\nG1 X4 E0.2\n"),
        ("relative_xyz", "G91\nG1 X2 E.1\nPAUSE\nG1 Z.2\nG1 X2 E.1\n"),
        (
            "arc",
            "G1 X1 Y0 E.1\nG2 X-1 Y0 I-1 J0 E.2\nPAUSE\nG1 Z.4\nG1 X1 E.1\n",
        ),
        (
            "bad_arc",
            "G1 X1 Y0 E.1\nG2 X-2 Y0 I-1 J0 E.2\nPAUSE\nG1 Z.4\nG1 X1 E.1\n",
        ),
        (
            "opaque",
            "G1 X2 E.1\nPRINT_START EXTRUDER=0\nG1 X0 Y0 Z.4\nG1 X2 E.1\n",
        ),
        ("unknown", "G1 X2 E.1\nG10\nG1 X0 Y0 Z.4\nG1 X2 E.1\n"),
        ("duplicate", "G1 X2 E.1 E.2\nG1 X0 Y0 Z.4\nG1 X2 E.1\n"),
        (
            "aliases",
            "; TYPE: External perimeter\nG1 X2 E.1\nPAUSE\n; TYPE: Support material\nG1 Z.4\nG1 X4 E.1\n",
        ),
        (
            "qidi_object",
            "M624 AQAAAAAAAAA=\nG1 X2 E.1\nM625\nPAUSE\nG1 Z.4\nG1 X4 E.1\n",
        ),
        (
            "flow_retract",
            "M221 S95\nG1 X2 E.1\nG1 E-.05\nPAUSE\nG1 Z.4\nG1 X4 E.1\n",
        ),
        (
            "g92_offset",
            "G1 X2 E.1\nG92 X0\nPAUSE\nG1 Z.4\nG1 X2 E.1\n",
        ),
        (
            "layer",
            ";LAYER: 1\nG1 X2 E.1\nPAUSE\n; CHANGE_LAYER\nG1 Z.4\nG1 X4 E.1\n",
        ),
    ];
    for (name, body) in cases {
        let path = temp.join(format!("{name}.gcode"));
        fs::write(&path, format!("{header}{body}")).unwrap();
        let actual = colour::scan(&path).unwrap();
        let (complete, pauses, issues, model_paths): (bool, usize, usize, &[u64]) = match name {
            "simple" | "absolute_e" | "relative_xyz" | "qidi_object" | "flow_retract"
            | "g92_offset" | "layer" => (true, 1, 0, &[1, 1]),
            "arc" => (true, 1, 0, &[13, 1]),
            "bad_arc" => (false, 1, 1, &[1, 1]),
            "opaque" => (true, 0, 0, &[2]),
            "unknown" => (false, 0, 1, &[2]),
            "duplicate" => (false, 0, 1, &[1]),
            "aliases" => (true, 1, 0, &[1, 0]),
            _ => panic!("unrecorded colour case: {name}"),
        };
        assert_eq!(actual["complete"], complete, "{name}");
        assert_eq!(actual["issues"].as_array().unwrap().len(), issues, "{name}");
        assert_eq!(actual["pauses"].as_array().unwrap().len(), pauses, "{name}");
        let counts: Vec<u64> = actual["sections"]
            .as_array()
            .unwrap()
            .iter()
            .map(|section| section["model_paths"].as_u64().unwrap())
            .collect();
        assert_eq!(counts, model_paths, "{name}");
        assert_eq!(actual["tools"], json!([0]), "{name}");
        assert_eq!(
            actual["gcode"],
            json!(evidence::artifact(&path).unwrap()),
            "{name}"
        );
        assert_eq!(actual["pause_state_restoration"], "unverified", "{name}");
    }
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn colour_scan_keeps_retained_slice_segment_counts() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    for (relative, count) in [
        ("assets/slicer-tests/run-qidi/plate_1.gcode", 2943),
        ("assets/slicer-tests/run-cube/plate_1.gcode", 3059),
        (
            "assets/slicer-tests/big-qidi/plate_1.gcode",
            13405,
        ),
    ] {
        let path = repo.join(relative);
        assert!(path.is_file(), "missing retained G-code: {relative}");
        let actual = colour::scan(&path).unwrap();
        assert_eq!(actual["complete"], true, "{relative}");
        assert_eq!(actual["issues"], json!([]), "{relative}");
        assert_eq!(actual["pauses"], json!([]), "{relative}");
        assert_eq!(actual["tools"], json!([0]), "{relative}");
        assert_eq!(
            actual["sections"].as_array().unwrap().len(),
            1,
            "{relative}"
        );
        assert_eq!(actual["sections"][0]["model_paths"], count, "{relative}");
    }
}
