use threedp_rs::sim_engine::process::Parser;

#[test]
fn travel_wipe_arcs_share_bounded_geometry_with_fs02_without_double_subdivision() {
    use std::collections::BTreeMap;
    use threedp_rs::{deposition as d, sim_engine::process::Kind};
    let text = "G90\nM83\nT0\nG1 X1 Y0 Z0.2 F1200\nG3 X0 Y1 I-1 J0 E-0.1\nG2 Z0.4 I0 J-1 E-0.2\n";
    let opts = d::ImportOptions {
        arc_step_mm: 0.25,
        arc_chord_error_mm: 0.01,
        filament_diameter_mm: BTreeMap::from([(0, 1.75)]),
        ..d::ImportOptions::default()
    };
    let plan = d::import_reader(text.as_bytes(), &opts).unwrap();
    let mut parser = Parser::new(0.25, 0.01, 100).unwrap();
    let mut moves = Vec::new();
    for (line, text) in text.lines().enumerate() {
        moves.extend(parser.consume(line + 1, text).unwrap());
    }
    assert_eq!(parser.issue_count, 0);
    let area = std::f64::consts::PI * 1.75_f64.powi(2) / 4.;
    for (line, sweep, dz, actuator) in [
        (5, std::f64::consts::FRAC_PI_2, 0., -0.1),
        (6, std::f64::consts::TAU, 0.2, -0.2),
    ] {
        let pieces = moves.iter().filter(|m| m.line == line).collect::<Vec<_>>();
        assert!(pieces.len() > 2);
        let event = plan
            .events
            .iter()
            .find(|e| e.source_line == Some(line))
            .unwrap();
        assert_eq!(event.spans.len(), pieces.len());
        let mut length = 0.;
        let mut commanded = 0.;
        for (item, span) in pieces.iter().zip(&event.spans) {
            assert_eq!(item.kind, Kind::Travel);
            assert!(item.retracted && item.wipe);
            assert_eq!(item.extrusion_mm, 0.);
            let a = item.start.unwrap();
            let b = item.end.unwrap();
            assert_eq!(span.start.0, a);
            assert_eq!(span.end.0, b);
            for p in [a, b] {
                assert!((p[0].hypot(p[1]) - 1.).abs() < 1e-12);
            }
            let midpoint_radius = ((a[0] + b[0]) / 2.).hypot((a[1] + b[1]) / 2.);
            assert!(1. - midpoint_radius <= opts.arc_chord_error_mm + 1e-12);
            assert!((span.volumes.commanded_mm3.unwrap() - item.e_cmd_mm * area).abs() < 1e-12);
            assert_eq!(span.volumes.deposited_command_mm3, Some(0.));
            length += item.length_mm;
            commanded += item.e_cmd_mm;
        }
        let n = pieces.len() as f64;
        let polygon_length = (2. * n * (sweep / (2. * n)).sin()).hypot(dz);
        assert!((length - polygon_length).abs() < 1e-12);
        assert!(length <= sweep.hypot(dz) + 1e-12);
        assert!((commanded - actuator).abs() < 1e-12);
    }
    assert_eq!(moves.last().unwrap().end, Some([0., 1., 0.4]));
    assert_eq!(parser.extrusion.placed_mm, 0.);
}

#[test]
fn travel_arc_subdivision_limit_is_retained_by_text_and_import_routes() {
    use threedp_rs::deposition as d;
    let text = "G90\nM83\nT0\nG1 X1 Y0 Z0.2 F1200\nG3 I-1 J0\n";
    let mut parser = Parser::new(0.00001, 0.01, 100).unwrap();
    let mut moves = Vec::new();
    for (line, text) in text.lines().enumerate() {
        moves.extend(parser.consume(line + 1, text).unwrap());
    }
    assert!(moves.is_empty());
    assert_eq!(parser.issue_count, 1);
    assert!(
        parser
            .issues
            .iter()
            .any(|i| i["reason"] == "Arc subdivision budget exceeded")
    );
    let opts = d::ImportOptions {
        arc_step_mm: 0.00001,
        ..d::ImportOptions::default()
    };
    assert_eq!(
        d::import_reader(text.as_bytes(), &opts).unwrap_err().code,
        "budget_exceeded"
    );
}
