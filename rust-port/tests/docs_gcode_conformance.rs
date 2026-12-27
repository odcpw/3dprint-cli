use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(binary: &Path, path: &Path, scan_lines: Option<&str>) -> (i32, Value) {
    let mut command = Command::new(binary);
    command.args(["doc", "parse-gcode"]).arg(path);
    if let Some(count) = scan_lines {
        command.args(["--scan-lines", count]);
    }
    let output = command.output().unwrap();
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        output.status.code().unwrap(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

#[test]
fn parse_gcode_header_matches_python_setpoints_conflicts_and_refusals() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let python = repo.join("3dp");
    let rust = Path::new(env!("CARGO_BIN_EXE_threedp-rs"));
    let root = std::env::temp_dir().join(format!("3dp-rs-doc-gcode-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let cases = [
        (
            "qidi",
            "M140 S60\nM104 S220\nPRINT_START BED=60 HOTEND=220 CHAMBER=0 EXTRUDER=0\nM190 S60\n",
            None,
        ),
        (
            "prusa",
            "M140 S60 ; bed\nM190 S60\nM104 S215\nM109 S215\n",
            None,
        ),
        (
            "macro_default",
            "PRINT_START BED=100 HOTEND=260 EXTRUDER=0\n",
            None,
        ),
        (
            "conflict",
            "M140 S55\nM104 S210\nPRINT_START BED=60 HOTEND=220 CHAMBER=40\n",
            None,
        ),
        ("end_only", "G1 X1 Y1\nPRINT_END\nM140 S0\nM104 S0\n", None),
        (
            "comment",
            "; PRINT_START BED=60 HOTEND=220\nM140 S65\nM104 S230\n",
            None,
        ),
        (
            "placeholder",
            "PRINT_START BED=[first_layer_bed_temperature] HOTEND=220\n",
            None,
        ),
        (
            "duplicate",
            "PRINT_START BED=60 HOTEND=220\nPRINT_START BED=70 HOTEND=230\n",
            None,
        ),
        (
            "truncated",
            "; comment\nPRINT_START BED=60 HOTEND=220\n",
            Some("1"),
        ),
        ("zero_scan", "PRINT_START BED=60 HOTEND=220\n", Some("0")),
        ("empty", "", None),
    ];
    for (name, header, scan_lines) in cases {
        let path = root.join(format!("{name}.gcode"));
        fs::write(&path, header).unwrap();
        let (python_code, python_output) = run(&python, &path, scan_lines);
        let (rust_code, rust_output) = run(rust, &path, scan_lines);
        assert_eq!(rust_code, python_code, "{name}: {rust_output}");
        assert_eq!(
            rust_output["print_start"], python_output["print_start"],
            "{name}"
        );
        if rust_code != 0 {
            assert_eq!(
                rust_output["error"]["code"], python_output["error"]["code"],
                "{name}"
            );
        }
    }
    let missing = root.join("absent.gcode");
    let (python_code, python_output) = run(&python, &missing, None);
    let (rust_code, rust_output) = run(rust, &missing, None);
    assert_eq!(rust_code, python_code);
    assert_eq!(rust_output["error"]["code"], python_output["error"]["code"]);
    fs::remove_dir_all(root).unwrap();
}
