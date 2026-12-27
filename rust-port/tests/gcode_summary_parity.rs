use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn matches_saved_python_gcode_and_mesh_summaries() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let fixture = root.join("tests/fixtures");
    let gcode = fixture.join("gcode-summary.gcode");
    let painted = root.join("../tests/fixtures/qidi-two-colour-cube.3mf");
    let ascii = fixture.join("gcode-summary-ascii.stl");
    let binary = fixture.join("gcode-summary-binary.stl");
    let golden: Value = serde_json::from_slice(
        &std::fs::read(fixture.join("gcode-summary-golden.json")).expect("Python golden file"),
    )
    .expect("Python golden JSON");
    for (name, args) in [
        ("gcode_only", vec![gcode.as_os_str()]),
        ("gcode_ascii", vec![gcode.as_os_str(), ascii.as_os_str()]),
        (
            "gcode_painted",
            vec![gcode.as_os_str(), painted.as_os_str()],
        ),
        (
            "ascii_stl",
            vec![std::ffi::OsStr::new("--mesh"), ascii.as_os_str()],
        ),
        (
            "binary_stl",
            vec![std::ffi::OsStr::new("--mesh"), binary.as_os_str()],
        ),
        (
            "painted_3mf",
            vec![std::ffi::OsStr::new("--mesh"), painted.as_os_str()],
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_gcode-summary"))
            .args(args)
            .output()
            .expect("launch Rust helper");
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let actual: Value = serde_json::from_slice(&output.stdout).expect("Rust helper JSON");
        assert_eq!(actual, golden[name], "{name}");
    }
}

const CORE: &str = "http://schemas.microsoft.com/3dmanufacturing/core/2015/02";

fn archive_summary(parts: &[(&str, &str)]) -> std::process::Output {
    use std::io::Write;
    let path = std::env::temp_dir().join(format!("summary-{}.3mf", uuid::Uuid::new_v4()));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    zip.start_file("_rels/.rels", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(format!(r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/{}" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#,parts[0].0).as_bytes()).unwrap();
    for (name, text) in parts {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_gcode-summary"))
        .arg("--mesh")
        .arg(&path)
        .output()
        .unwrap();
    std::fs::remove_file(path).unwrap();
    output
}
fn xml_summary(xml: &str) -> std::process::Output {
    archive_summary(&[("3D/3dmodel.model", xml)])
}
fn parsed(output: std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}
fn tetra(id: u32, scale: f64) -> String {
    format!(
        r#"<object id="{id}"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="{scale}" y="0" z="0"/><vertex x="0" y="{scale}" z="0"/><vertex x="0" y="0" z="{scale}"/><vertex x="999999" y="999999" z="999999"/></vertices><triangles><triangle v1="0" v2="2" v3="1"/><triangle v1="0" v2="1" v3="3"/><triangle v1="0" v2="3" v3="2"/><triangle v1="1" v2="2" v3="3"/></triangles></mesh></object>"#
    )
}
fn model(objects: &str, build: &str, extra: &str) -> String {
    format!(
        r#"<model xmlns="{CORE}" {extra}><resources>{objects}</resources><build>{build}</build></model>"#
    )
}

#[test]
fn xml_mesh_probe_handles_namespaces_entities_and_markup_without_fake_geometry() {
    let xml = format!(
        r#"<m:model xmlns:m="{CORE}" xmlns:p="urn:paint" xmlns:f="urn:foreign">
        <!-- <vertex x="999" y="999" z="999"/><triangle/> -->
        <m:metadata><![CDATA[<vertex x="999"/><triangle/>]]></m:metadata>
        <m:resources><m:object id="1"><m:mesh><m:vertices>
        <m:vertex z="3" y="2" x="&#49;" extra="greater > less &lt;"/>
        <f:vertex x="999" y="999" z="999"/>
        <m:vertex x="-1e0" y="-2" z="-3"></m:vertex>
        </m:vertices><m:triangles>
        <m:triangle v1="0" v2="1" v3="0" p:paint_color="1"/>
        <m:triangle v1="1" v2="0" v3="1" not_paint_color="1"/>
        </m:triangles></m:mesh></m:object></m:resources>
        <m:build><m:item objectid="1"/></m:build></m:model>"#
    );
    let actual = parsed(xml_summary(&xml));
    assert_eq!(actual["bbox_mm"], serde_json::json!([2., 4., 6.]));
    assert_eq!(actual["triangles"], 2);
    assert_eq!(actual["painted_triangles"], 1);
}

#[test]
fn bounds_follow_nested_build_transforms_and_only_referenced_vertices() {
    let s = std::f64::consts::FRAC_1_SQRT_2;
    let objects = format!(
        r#"{}{}<object id="3"><components><component objectid="1" transform="{s} {s} 0 -{s} {s} 0 0 0 1 4 5 6"/></components></object>"#,
        tetra(1, 1.),
        tetra(2, 1000.)
    );
    let actual = parsed(xml_summary(&model(
        &objects,
        r#"<item objectid="3" transform="2 0 0 0 2 0 0 0 2 10 20 30"/><item objectid="2" printable="false"/>"#,
        "",
    )));
    let spans = actual["bbox_mm"].as_array().unwrap();
    for (value, expected) in spans.iter().zip([4. * s, 2. * s, 2.]) {
        assert!((value.as_f64().unwrap() - expected).abs() < 1e-12);
    }
    assert_eq!(actual["triangles"], 8); // Resource count, independent of placement multiplicity.
}

#[test]
fn instances_units_and_submillimeter_limits_are_preserved() {
    for (unit, scale) in [
        ("micron", 0.001),
        ("millimeter", 1.),
        ("centimeter", 10.),
        ("inch", 25.4),
        ("foot", 304.8),
        ("meter", 1000.),
    ] {
        let actual = parsed(xml_summary(&model(
            &tetra(1, 1.),
            r#"<item objectid="1"/><item objectid="1" transform="1 0 0 0 1 0 0 0 1 2 0 0"/>"#,
            &format!("unit=\"{unit}\""),
        )));
        for (value, expected) in
            actual["bbox_mm"]
                .as_array()
                .unwrap()
                .iter()
                .zip([3. * scale, scale, scale])
        {
            assert!((value.as_f64().unwrap() - expected).abs() < 1e-10);
        }
    }
    let actual = parsed(xml_summary(&model(
        &tetra(1, 270.0004),
        r#"<item objectid="1"/>"#,
        "",
    )));
    assert!(actual["bbox_mm"][0].as_f64().unwrap() > 270.000001);
}

#[test]
fn production_parts_use_root_build_and_part_scoped_object_ids() {
    let root = model(
        r#"<object id="1"><components><component objectid="1" p:path="/3D/child.model" transform="1 0 0 0 1 0 0 0 1 2 0 0"/></components></object>"#,
        r#"<item objectid="1"/><item objectid="1" p:path="/3D/child.model"/>"#,
        r#"xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06" requiredextensions="p""#,
    );
    let child = model(
        &format!("{}{}", tetra(1, 1.), tetra(2, 10000.)),
        r#"<item objectid="2"/>"#,
        "",
    );
    let actual = parsed(archive_summary(&[
        ("3D/root.model", &root),
        ("3D/child.model", &child),
    ]));
    assert_eq!(actual["bbox_mm"], serde_json::json!([3., 1., 1.]));
}

#[test]
fn invalid_geometry_cannot_produce_trusted_bounds() {
    let valid = model(&tetra(1, 1.), r#"<item objectid="1"/>"#, "");
    for xml in [
        valid.replace("</model>", "</wrong>"),
        valid.replace("x=\"0\"", "x=\"bad\""),
        valid.replace("x=\"0\"", "x=\"NaN\""),
        valid.replace("x=\"0\"", "x=\"inf\""),
        valid.replace("x=\"0\"", "x=\"1\" x=\"2\""),
        valid.replace("x=\"0\"", ""),
        valid.replace("v1=\"0\"", "v1=\"999\""),
        valid.replace("objectid=\"1\"", "objectid=\"9\""),
        model(
            r#"<object id="1"><components><component objectid="1"/></components></object>"#,
            r#"<item objectid="1"/>"#,
            "",
        ),
        valid.replace(
            "<item objectid",
            "<item transform=\"NaN 0 0 0 1 0 0 0 1 0 0 0\" objectid",
        ),
        model(
            &tetra(1, 1.),
            r#"<item objectid="1"/>"#,
            r#"xmlns:v="urn:unknown-volume" requiredextensions="v""#,
        ),
    ] {
        let output = xml_summary(&xml);
        assert!(!output.status.success(), "accepted {xml}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn stl_probe_rejects_nonfinite_and_incomplete_vertices() {
    for body in ["vertex NaN 0 0", "vertex inf 0 0", "vertex 1 2"] {
        let path = std::env::temp_dir().join(format!("summary-{}.stl", uuid::Uuid::new_v4()));
        std::fs::write(
            &path,
            format!(
                "solid test\nfacet normal 0 0 1\nouter loop\n{body}\nendloop\nendfacet\nendsolid\n"
            ),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_gcode-summary"))
            .arg("--mesh")
            .arg(&path)
            .output()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(!output.status.success(), "accepted {body}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn mixed_unit_parts_are_not_certified_without_slicer_semantics() {
    let root = model(
        "",
        r#"<item objectid="1" p:path="/3D/child.model"/>"#,
        r#"xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06""#,
    );
    let child = model(&tetra(1, 1.), "", r#"unit="inch""#);
    let output = archive_summary(&[("3D/root.model", &root), ("3D/child.model", &child)]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("different units"));
}
