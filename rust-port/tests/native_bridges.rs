//! Anchors are real native deposition on actual hash-bound, profile-sectioned
//! sources. Constructed examples qualify software geometry only. Circular
//! candidate process, physical sag/strength and nozzle qualification remain open.
use std::path::Path;
use threedp_rs::{
    deposition as d, evidence, fill, manufacturing as m, native_foundation as f, planar as p,
};

#[path = "fixtures/fslicer_bridge.rs"]
mod fixture;
use fixture::*;

fn distance(point: [f64; 2], a: [f64; 3], z: [f64; 3]) -> f64 {
    let v = [z[0] - a[0], z[1] - a[1]];
    let w = [point[0] - a[0], point[1] - a[1]];
    let t = ((w[0] * v[0] + w[1] * v[1]) / (v[0] * v[0] + v[1] * v[1])).clamp(0., 1.);
    (w[0] - t * v[0]).hypot(w[1] - t * v[1])
}
fn deficit(point: [f64; 2], paths: &[d::NativePath]) -> f64 {
    paths
        .iter()
        .flat_map(|p| {
            p.points
                .windows(2)
                .map(move |s| distance(point, s[0].0, s[1].0) - p.bead.width_mm / 2.)
        })
        .fold(f64::INFINITY, f64::min)
        .max(0.)
}

fn diagonal_source_and_roots(
    c: &Case,
    intent: &d::DepositionPlan,
    report: &f::FoundationReport,
    sections: &p::SectionedPlan,
) {
    let accuracy = p::AccuracyPolicy::default();
    let q = p::Quantizer::new(&accuracy).unwrap();
    let source_pillars = polygon([100., 100.], [104., 106.])
        .boolean(
            &polygon([112., 100.], [116., 106.]),
            p::BooleanOp::Union,
            &accuracy,
            &mut budget(),
        )
        .unwrap()
        .polygons;
    for section in sections.objects[0]
        .iter()
        .filter(|s| s.slab.index < c.bridge_layer)
    {
        for (a, z) in [
            (&section.polygons, &source_pillars),
            (&source_pillars, &section.polygons),
        ] {
            assert!(
                a.boolean(z, p::BooleanOp::Difference, &accuracy, &mut budget())
                    .unwrap()
                    .polygons
                    .regions
                    .is_empty(),
                "actual prior source section must be exactly the two pillars"
            );
        }
    }
    assert_eq!(report.model_roots.len(), intent.paths.len());
    assert!(report.model_roots.iter().all(|root| matches!(
        root.root,
        f::ModelRoot::BedPlane | f::ModelRoot::PriorModelDeposition { .. }
    )));
    for path in intent.paths.values() {
        assert_eq!(path.role, d::ExtrusionRole::Model);
        assert_eq!(path.points.len(), 2);
        assert_ne!(path.points[0].0[0], path.points[1].0[0]);
        assert_ne!(path.points[0].0[1], path.points[1].0[1]);
        let (x0, x1) = if path.id.starts_with("diagonal:left:") {
            (100., 104.)
        } else {
            assert!(path.id.starts_with("diagonal:right:"));
            (112., 116.)
        };
        let radius = path.bead.width_mm / 2.;
        assert_eq!(radius, 0.16);
        for point in &path.points {
            assert!(point.0[0] - radius >= x0 && point.0[0] + radius <= x1);
            assert!(point.0[1] - radius >= 100. && point.0[1] + radius <= 106.);
            assert!(source_pillars.contains_point(q.point([point.0[0], point.0[1]]).unwrap()));
        }
    }
    f::verify(report, intent, &d::Limits::default(), &mut budget()).unwrap();
}

fn whole_coverage_bound(
    c: &Case,
    sections: &p::SectionedPlan,
    intent: &d::DepositionPlan,
    bridge: &fill::BridgeResult,
) {
    // Analytic envelope for ALL nominal sweeps, independent of the bridge's
    // own coverage report: complete axial row-core unions plus closed boundary
    // strokes cover each pillar/ordinary roof except rounded exterior corners.
    // At bridge birth the ordinary domains stop at the radius/2 endpoint seams.
    // Include BOTH repeated cap scallops between rows and the top/bottom edge
    // strips, not merely the first-row corners. No bridge coverage report is
    // used as the oracle for the deficit bound.
    let mut ys = bridge
        .paths
        .iter()
        .map(|p| p.points[0].0[1])
        .collect::<Vec<_>>();
    ys.sort_by(f64::total_cmp);
    assert!(ys.len() > 2);
    assert!(ys.windows(2).all(|v| v[1] - v[0] <= 0.16 + 1e-12));
    for path in &bridge.paths {
        assert!(path.points[0].0[0] < 104.);
        assert!(path.points[1].0[0] > 104. + c.span);
    }
    let low = ys[0] - 0.08 - 100.;
    let high = 106. - ys.last().unwrap() - 0.08;
    assert!((0. ..0.1).contains(&low));
    assert!((0. ..0.1).contains(&high));
    let corner_deficit = (4. - std::f64::consts::PI) * 0.16_f64.powi(2);
    let radius = 0.08_f64;
    let seam = radius / 2.;
    let left_end = bridge.paths[0].points[0].0[0];
    let right_end = bridge.paths[0].points[1].0[0];
    assert!(
        bridge
            .paths
            .iter()
            .all(|p| p.points[0].0[0] == left_end && p.points[1].0[0] == right_end)
    );
    let left_gap = left_end - (103. + seam);
    let right_gap = (105. + c.span - seam) - right_end;
    assert!((0. ..radius).contains(&left_gap));
    assert!((0. ..radius).contains(&right_gap));
    // Integral from sqrt(r²-d²) to h of (d - sqrt(r²-v²)) dv:
    // the uncovered cap sliver between a straight ordinary boundary and a row.
    let gap_integral = |d: f64, h: f64| {
        let v0 = (radius * radius - d * d).sqrt();
        if h <= v0 {
            return 0.;
        }
        let primitive = |v: f64| {
            0.5 * (v * (radius * radius - v * v).max(0.).sqrt()
                + radius * radius * (v / radius).asin())
        };
        d * (h - v0) - (primitive(h) - primitive(v0))
    };
    let endpoint_deficit = [left_gap, right_gap]
        .into_iter()
        .map(|d| {
            ys.windows(2)
                .map(|v| 2. * gap_integral(d, (v[1] - v[0]) / 2.))
                .sum::<f64>()
                + 2. * gap_integral(d, radius)
        })
        .sum::<f64>();
    let first_deficit =
        2. * corner_deficit + (c.span + 2. - 2. * seam) * (low + high) + endpoint_deficit;
    assert!(left_gap.max(right_gap) < 0.1);
    ordinary_bridge_overlap_bound(c, sections, intent, bridge);
    assert!(
        first_deficit / ((8. + c.span) * 6.) < 0.02,
        "whole roof nominal deficit bound {first_deficit} remains below original FS00 2% gate"
    );
    assert!((2f64.sqrt() - 1.) * 0.16 < 0.1);
    let a = p::AccuracyPolicy::default();
    let q = p::Quantizer::new(&a).unwrap();
    for s in &sections.objects[0] {
        let paths = intent
            .paths
            .values()
            .filter(|p| p.stratum.top_z_mm == q.mm(s.slab.top))
            .collect::<Vec<_>>();
        assert!(
            !paths.is_empty(),
            "missing complete source slab {}",
            s.slab.index
        );
        let expected_area = if s.slab.index < c.bridge_layer {
            48.
        } else {
            (8. + c.span) * 6.
        };
        assert!((s.polygons.area_mm2(&a).unwrap() - expected_area).abs() < 1e-8);
        let desired = paths.iter().map(|p| p.desired_volume_mm3).sum::<f64>();
        let line_integral = paths
            .iter()
            .map(|p| {
                p.points
                    .windows(2)
                    .map(|v| (v[1].0[0] - v[0].0[0]).hypot(v[1].0[1] - v[0].0[1]))
                    .sum::<f64>()
                    * match p.role {
                        d::ExtrusionRole::Bridge => std::f64::consts::PI * 0.16_f64.powi(2) / 4.,
                        _ => {
                            p.bead.height_mm * (0.32 - p.bead.height_mm)
                                + std::f64::consts::PI * p.bead.height_mm.powi(2) / 4.
                        }
                    }
            })
            .sum::<f64>();
        assert!((desired - line_integral).abs() < 1e-10);
    }
}

// Every ordinary capsule lies inside its declared rectangle: all segment
// endpoints are at least r from each edge, and rectangles are convex. Therefore
// its intersection with bridge coverage is bounded by these envelopes. This is
// a conservative overlap audit, not a claim that an envelope is deposited solid.
fn ordinary_bridge_overlap_bound(
    c: &Case,
    sections: &p::SectionedPlan,
    intent: &d::DepositionPlan,
    bridge: &fill::BridgeResult,
) {
    let a = policy().accuracy;
    let q = p::Quantizer::new(&a).unwrap();
    let slab = sections
        .slabs
        .iter()
        .find(|s| s.index == c.bridge_layer)
        .unwrap();
    let seam = bridge.policy.diameter_mm / 4.;
    let domains = [(100., 103. + seam), (105. + c.span - seam, 108. + c.span)];
    for path in intent
        .paths
        .values()
        .filter(|p| p.stratum.top_z_mm == q.mm(slab.top) && p.role != d::ExtrusionRole::Bridge)
    {
        let (lo, hi) = domains
            .iter()
            .copied()
            .find(|&(lo, hi)| path.points.iter().all(|pt| pt.0[0] >= lo && pt.0[0] <= hi))
            .unwrap();
        let r = path.bead.width_mm / 2.;
        assert_eq!(r, 0.16);
        assert!(path.points.iter().all(|p| p.0[0] - r >= lo - 1e-12
            && p.0[0] + r <= hi + 1e-12
            && p.0[1] - r >= 100. - 1e-12
            && p.0[1] + r <= 106. + 1e-12));
    }
    let mut overlap_area_upper_bound = 0.;
    for (lo, hi) in domains {
        let overlap = polygon([lo, 100.], [hi, 106.])
            .boolean(
                &bridge.coverage,
                p::BooleanOp::Intersection,
                &a,
                &mut budget(),
            )
            .unwrap();
        overlap_area_upper_bound += overlap.polygons.area_mm2(&a).unwrap();
    }
    let analytic_overlap_area_bound = 2. * seam * 6.;
    assert!(
        overlap_area_upper_bound > 0.,
        "the explicit endpoint seam is not disjoint"
    );
    assert!(overlap_area_upper_bound <= analytic_overlap_area_bound + 1e-10);
    assert!(analytic_overlap_area_bound <= 0.48 + 1e-12);
    // Nominal footprint-area x slab-height proxy only. It is NOT the circular
    // or rounded-bead line volume; the latter remains checked per actual path.
    let nominal_overlap_area_height_proxy = overlap_area_upper_bound * q.mm(slab.top - slab.bottom);
    assert!(nominal_overlap_area_height_proxy <= 0.0768 + 1e-12);
    assert!(bridge.excess.regions.is_empty());
}

#[test]
fn circular_diameter_must_equal_its_own_actual_profile_slab() {
    let c = fixture(8., false);
    let (intent, report, sections) = previous(&c, false, false);
    let slab = sections
        .slabs
        .iter()
        .find(|s| s.index == c.bridge_layer)
        .unwrap();
    assert_eq!((slab.bottom, slab.top), (52000, 68000));
    let mut oversized = policy();
    oversized.diameter_mm = 0.32;
    assert_eq!(
        fill::generate_bridges(
            &intent,
            &report,
            "model",
            c.bridge_layer,
            &polygon([103., 100.], [105. + c.span, 106.]),
            &oversized,
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "bridge_policy"
    );
    let valid = generate(&c, &intent, &report);
    assert!(!valid.paths.is_empty());
    assert!(valid.witnesses.iter().all(|w| w.bead_bottom_z_mm == 0.52));
}

#[test]
fn diagonal_middle_capsules_anchor_one_real_roof_row_and_finite_ends_refuse() {
    let c = fixture(8., false);
    let mut bridge_policy = policy();
    bridge_policy.spacing_mm = 0.16;
    bridge_policy.phase_mm = 103.;
    let target = polygon([103., 102.9], [113., 103.2]);
    let run = |intent: &d::DepositionPlan, report: &f::FoundationReport| {
        fill::generate_bridges(
            intent,
            report,
            "model",
            c.bridge_layer,
            &target,
            &bridge_policy,
            &d::Limits::default(),
            &mut budget(),
        )
        .unwrap()
    };
    let (intent, report, sections) = diagonal_previous(&c, false, false);
    diagonal_source_and_roots(&c, &intent, &report, &sections);
    let roof = sections.objects[0]
        .iter()
        .find(|s| s.slab.index == c.bridge_layer)
        .unwrap();
    assert!(
        target
            .boolean(
                &roof.polygons,
                p::BooleanOp::Difference,
                &bridge_policy.accuracy,
                &mut budget(),
            )
            .unwrap()
            .polygons
            .regions
            .is_empty(),
        "the narrow row target must lie in the actual roof section"
    );
    assert_eq!(
        (sections.slabs[3].bottom, sections.slabs[3].top),
        (52000, 68000)
    );
    let left_id = format!("diagonal:left:{}", c.bridge_layer - 1);
    let right_id = format!("diagonal:right:{}", c.bridge_layer - 1);
    let left = &intent.paths[&left_id];
    let right = &intent.paths[&right_id];
    // Distance to each finite segment is convex along the stated X interval.
    // At both ends the whole radius-0.08 new disk fits in the actual
    // radius-0.16 prior capsule, proving more than 0.32 mm on each side.
    for (prior, xs) in [(left, [103.085, 103.42]), (right, [112.58, 112.915])] {
        for x in xs {
            assert!(distance([x, 103.], prior.points[0].0, prior.points[1].0) + 0.08 < 0.16);
        }
    }
    // The old four-box diagonal approximation misses this middle support:
    // its common horizontal strip stops before the row's transverse slab,
    // and its nearest end-cap square begins beyond a minimum-length anchor.
    let q = p::Quantizer::new(&bridge_policy.accuracy).unwrap();
    assert_eq!(
        q.tick(left.points[0].0[1] + left.bead.width_mm / 2.)
            .unwrap(),
        q.tick(103. - bridge_policy.diameter_mm / 2.).unwrap()
    );
    let cap_half_side = left.bead.width_mm / (2. * 2f64.sqrt());
    assert!(left.points[1].0[0] - cap_half_side > 103.085 + 0.32);
    assert!(right.points[0].0[0] + cap_half_side < 112.915 - 0.32);

    let bridge = run(&intent, &report);
    assert_eq!(
        bridge.source_sha256,
        c.frozen.candidate().objects()[0].geometry.artifact.sha256
    );
    assert_eq!(bridge.selected_axis, fill::Axis::X);
    assert_eq!(bridge.paths.len(), 1);
    assert_eq!(bridge.witnesses.len(), 1);
    assert!(bridge.junction_paths.is_empty());
    assert!(bridge.excess.regions.is_empty());
    assert!(!bridge.unfilled.regions.is_empty());
    assert!(bridge.process_pending);
    let x_attempt = bridge
        .attempts
        .iter()
        .find(|a| a.axis == fill::Axis::X)
        .unwrap();
    assert_eq!(x_attempt.accepted_rows, 1);
    assert!(x_attempt.unsupported.is_empty(), "{x_attempt:?}");
    let path = &bridge.paths[0];
    assert_eq!(path.role, d::ExtrusionRole::Bridge);
    assert_eq!(path.points.len(), 2);
    assert_eq!(q.tick(path.points[0].0[0]).unwrap(), 10308500);
    assert_eq!(q.tick(path.points[1].0[0]).unwrap(), 11291500);
    assert!(
        path.points
            .iter()
            .all(|point| q.tick(point.0[1]).unwrap() == 10300000)
    );
    assert!(
        path.points
            .iter()
            .all(|point| q.tick(point.0[2]).unwrap() == 68000)
    );
    let row_length_mm = path.points[1].0[0] - path.points[0].0[0];
    let row_volume_mm3 = row_length_mm * std::f64::consts::PI * 0.16_f64.powi(2) / 4.;
    assert!((path.desired_volume_mm3 - row_volume_mm3).abs() < 1e-11);
    assert!((bridge.desired_volume_mm3 - row_volume_mm3).abs() < 1e-11);
    let witness = &bridge.witnesses[0];
    assert_eq!(witness.path_id, path.id);
    assert_eq!(witness.anchors[0].supporting_paths, vec![left_id.clone()]);
    assert_eq!(witness.anchors[1].supporting_paths, vec![right_id.clone()]);
    assert_eq!(
        (witness.previous_top_z_mm, witness.bead_bottom_z_mm),
        (0.52, 0.52)
    );
    assert!(witness.unsupported_span_mm > 8. && witness.unsupported_span_mm < 12.);
    for anchor in &witness.anchors {
        let [a, z] = anchor.full_footprint_interval_mm;
        assert!((z[0] - a[0]).hypot(z[1] - a[1]) >= 0.32);
        assert!(
            bridge
                .dependencies
                .iter()
                .any(|edge| { edge.before == anchor.supporting_paths[0] && edge.after == path.id })
        );
    }
    let target_area = target.area_mm2(&bridge_policy.accuracy).unwrap();
    let covered = bridge.coverage.area_mm2(&bridge_policy.accuracy).unwrap();
    let unfilled = bridge.unfilled.area_mm2(&bridge_policy.accuracy).unwrap();
    assert!((target_area - covered - unfilled).abs() < 1e-8);
    fill::verify_bridges(
        &intent,
        &report,
        &bridge,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();

    let (missing, missing_report, missing_sections) = diagonal_previous(&c, true, false);
    diagonal_source_and_roots(&c, &missing, &missing_report, &missing_sections);
    let no_right = run(&missing, &missing_report);
    assert!(no_right.paths.is_empty() && no_right.witnesses.is_empty());
    assert!(!no_right.unfilled.regions.is_empty());
    assert!(no_right.attempts.iter().any(|attempt| {
        attempt.axis == fill::Axis::X
            && attempt
                .unsupported
                .iter()
                .any(|row| row.code == "missing_rooted_anchor")
    }));

    let (finite, finite_report, finite_sections) = diagonal_previous(&c, false, true);
    diagonal_source_and_roots(&c, &finite, &finite_report, &finite_sections);
    let short_left = &finite.paths[&left_id];
    assert!(
        distance(
            [103.085, 103.],
            short_left.points[0].0,
            short_left.points[1].0
        ) < 0.08
    );
    assert!(short_left.points[1].0[0] + 0.08 - 103.085 < 0.32);
    let too_short = run(&finite, &finite_report);
    assert!(too_short.paths.is_empty() && too_short.witnesses.is_empty());
    assert!(!too_short.unfilled.regions.is_empty());
    assert!(too_short.attempts.iter().any(|attempt| {
        attempt.axis == fill::Axis::X
            && attempt
                .unsupported
                .iter()
                .any(|row| row.code == "short_anchor")
    }));
}

#[test]
fn whole_analytic_bridge_keeps_every_source_layer_roots_anchors_and_nominal_volume() {
    let c = fixture(8., false);
    let (intent, report, sections) = previous(&c, false, false);
    assert!(report.model_roots.iter().all(|r| matches!(
        r.root,
        f::ModelRoot::BedPlane | f::ModelRoot::PriorModelDeposition { .. }
    )));
    let original = serde_json::to_vec(&intent).unwrap();
    let r = generate(&c, &intent, &report);
    assert_eq!(serde_json::to_vec(&intent).unwrap(), original);
    assert_eq!(r.selected_axis, fill::Axis::X);
    assert!(!r.paths.is_empty());
    assert!(r.attempts[0].unsupported.is_empty(), "{:?}", r.attempts[0]);
    assert!(r.excess.regions.is_empty());
    assert!(r.process_pending);
    assert_eq!(r.witnesses.len(), r.paths.len());
    let mut expected = 0.;
    for (p, w) in r.paths.iter().zip(&r.witnesses) {
        assert_eq!(p.role, d::ExtrusionRole::Bridge);
        assert_eq!(p.bead.width_mm, 0.16);
        assert_eq!(p.bead.height_mm, 0.16);
        assert_eq!(w.unsupported_span_mm, 8.);
        assert_eq!(w.previous_top_z_mm, 0.52);
        assert_eq!(w.bead_bottom_z_mm, 0.52);
        for anchor in &w.anchors {
            let [a, z] = anchor.full_footprint_interval_mm;
            assert!((z[0] - a[0]).hypot(z[1] - a[1]) >= 0.32);
            assert!(!anchor.supporting_paths.is_empty());
            for id in &anchor.supporting_paths {
                assert!(intent.paths.contains_key(id));
                assert!(
                    r.dependencies
                        .iter()
                        .any(|d| d.before == *id && d.after == p.id)
                );
            }
        }
        let length =
            (p.points[1].0[0] - p.points[0].0[0]).hypot(p.points[1].0[1] - p.points[0].0[1]);
        expected += length * std::f64::consts::PI * 0.16_f64.powi(2) / 4.;
    }
    assert!((r.desired_volume_mm3 - expected).abs() < 1e-11);
    assert!(
        (r.nominal_coverage_area_height_proxy_mm3 - r.desired_volume_mm3).abs() > 0.1,
        "footprint proxy is not the circular line integral"
    );
    // Whole object's four real profile slabs: both complete pillar intentions
    // below birth; ordinary pillars clipped to the bounded endpoint seams PLUS
    // all bridge rows at birth. No successful row subset stands in for the roof.
    let merged = whole_intent(&c, &intent, &sections, &r);
    whole_coverage_bound(&c, &sections, &merged, &r);
    assert_eq!(
        merged
            .paths
            .values()
            .map(|p| p.stratum.id.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
    let a = p::AccuracyPolicy::default();
    let q = p::Quantizer::new(&a).unwrap();
    for s in &sections.objects[0] {
        let paths = merged
            .paths
            .values()
            .filter(|p| p.stratum.top_z_mm == q.mm(s.slab.top))
            .cloned()
            .collect::<Vec<_>>();
        assert!(!paths.is_empty());
        // Independent distance-to-segment witness across the entire actual
        // source section, including every exterior boundary and roof corners.
        for iy in 0..=120 {
            for ix in 0..=320 {
                let point = [100. + ix as f64 * 0.05, 100. + iy as f64 * 0.05];
                if s.polygons.contains_point(q.point(point).unwrap()) {
                    assert!(
                        deficit(point, &paths) <= 0.1,
                        "layer {} point {:?} deficit {}",
                        s.slab.index,
                        point,
                        deficit(point, &paths)
                    );
                }
            }
        }
    }
    fill::verify_bridges(&intent, &report, &r, &d::Limits::default(), &mut budget()).unwrap();
    // An unattested Bridge role remains unsupported. Only complete source
    // replay can seed the separate pending bridge ancestry.
    let selected = r.paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>();
    let current =
        f::classify(&merged, &selected, &a, &d::Limits::default(), &mut budget()).unwrap();
    assert!(
        current
            .models
            .iter()
            .all(|m| matches!(m.classification, f::FoundationClass::Unsupported { .. }))
    );
    let binding =
        fill::BridgeFoundation::new(&intent, &report, &r, &d::Limits::default(), &mut budget())
            .unwrap();
    let all_ids = merged.paths.keys().cloned().collect::<Vec<_>>();
    let complete = f::classify_with_bridges(
        &merged,
        &all_ids,
        &a,
        &[binding],
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert!(
        complete
            .model_roots
            .iter()
            .all(|m| !matches!(m.root, f::ModelRoot::Unsupported { .. }))
    );
    assert_eq!(
        complete
            .models
            .iter()
            .filter(|m| matches!(
                m.classification,
                f::FoundationClass::AnchoredBridgePendingProcess { .. }
            ))
            .count(),
        r.paths.len()
    );
    let reopened: f::FoundationReport =
        serde_json::from_slice(&serde_json::to_vec(&complete).unwrap()).unwrap();
    f::verify(&reopened, &merged, &d::Limits::default(), &mut budget()).unwrap();
}

#[test]
fn retained_twelve_mm_mesh_uses_all_actual_previous_slabs_and_keeps_exact_source() {
    let c = fixture(12., true);
    let source = c.frozen.candidate().objects()[0].geometry.artifact.clone();
    let (intent, report, sections) = previous(&c, false, false);
    assert_eq!(sections.slabs.len(), 50);
    assert_eq!(sections.slabs[36].top, 596000);
    assert_eq!(sections.slabs[37].top, 612000);
    assert_eq!(
        intent
            .paths
            .values()
            .map(|p| p.stratum.id.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        37
    );
    assert!(report.model_roots.iter().all(|r| matches!(
        r.root,
        f::ModelRoot::BedPlane | f::ModelRoot::PriorModelDeposition { .. }
    )));
    let r = generate(&c, &intent, &report);
    assert!(!r.paths.is_empty());
    assert!(r.attempts[0].unsupported.is_empty(), "{:?}", r.attempts[0]);
    for w in &r.witnesses {
        assert_eq!(w.unsupported_span_mm, 12.);
        assert_eq!(w.previous_top_z_mm, 5.96);
        assert_eq!(w.bead_bottom_z_mm, 5.96);
    }
    assert_eq!(r.source_sha256, source.sha256);
    assert_eq!(evidence::artifact(Path::new(&source.path)).unwrap(), source);
    assert!(r.process_pending);
    let merged = whole_intent(&c, &intent, &sections, &r);
    assert_eq!(
        merged
            .paths
            .values()
            .map(|p| p.stratum.id.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        50
    );
    whole_coverage_bound(&c, &sections, &merged, &r);
    let binding =
        fill::BridgeFoundation::new(&intent, &report, &r, &d::Limits::default(), &mut budget())
            .unwrap();
    let ids = merged.paths.keys().cloned().collect::<Vec<_>>();
    let complete = f::classify_with_bridges(
        &merged,
        &ids,
        &policy().accuracy,
        &[binding],
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    assert_eq!(complete.model_roots.len(), merged.paths.len());
    assert!(
        complete
            .model_roots
            .iter()
            .all(|m| !matches!(m.root, f::ModelRoot::Unsupported { .. })),
        "{:?}",
        complete
            .model_roots
            .iter()
            .filter(|m| matches!(m.root, f::ModelRoot::Unsupported { .. }))
            .collect::<Vec<_>>()
    );
    assert!(complete.models.iter().any(|m|matches!(&m.classification,f::FoundationClass::PriorFoundationPendingBridgeProcess{bridge_paths,contact_paths,..} if !bridge_paths.is_empty()&&contact_paths.is_empty())));
    assert!(complete.models.iter().any(|m| matches!(
        &m.classification,
        f::FoundationClass::AnchoredBridgePendingProcess { .. }
    )));
}
#[test]
fn missing_real_anchor_and_unrooted_last_slab_remain_located() {
    let c = fixture(8., false);
    for (missing, unrooted) in [(true, false), (false, true)] {
        let (intent, report, _) = previous(&c, missing, unrooted);
        let r = generate(&c, &intent, &report);
        assert!(r.paths.is_empty());
        assert!(!r.unfilled.regions.is_empty());
        assert!(
            r.attempts
                .iter()
                .flat_map(|a| &a.unsupported)
                .any(|u| u.code == "missing_rooted_anchor")
        );
    }
}
#[test]
fn complete_span_above_source_limit_is_not_split_or_relabelled() {
    let c = fixture(13., false);
    let (intent, report, _) = previous(&c, false, false);
    let r = generate(&c, &intent, &report);
    assert!(r.paths.is_empty());
    let refused = r
        .attempts
        .iter()
        .flat_map(|a| &a.unsupported)
        .filter(|u| u.code == "bridge_span_limit")
        .collect::<Vec<_>>();
    assert!(!refused.is_empty());
    assert!(refused.iter().all(|r| r.span_mm == Some(13.)));
    assert!(!r.unfilled.regions.is_empty());
}
#[test]
fn bridge_provenance_replay_rejects_rehashed_paths_and_honours_cancellation() {
    let c = fixture(8., false);
    let (intent, report, _) = previous(&c, false, false);
    let mut r = generate(&c, &intent, &report);
    r.paths[0].points[0].0[0] += 0.01;
    r.sha256.clear();
    r.sha256 = m::canonical_hash(&r).unwrap();
    assert_eq!(
        fill::verify_bridges(&intent, &report, &r, &d::Limits::default(), &mut budget())
            .unwrap_err()
            .code,
        "bridge_identity"
    );
    let good = generate(&c, &intent, &report);
    let merged = whole_intent(
        &c,
        &intent,
        &p::section_plan(&c.frozen, &policy().accuracy, &mut budget()).unwrap(),
        &good,
    );
    let mut binding = fill::BridgeFoundation::new(
        &intent,
        &report,
        &good,
        &d::Limits::default(),
        &mut budget(),
    )
    .unwrap();
    binding.generation_sha256 = "0".repeat(64);
    assert_eq!(
        f::classify_with_bridges(
            &merged,
            &good.paths.iter().map(|p| p.id.clone()).collect::<Vec<_>>(),
            &policy().accuracy,
            &[binding],
            &d::Limits::default(),
            &mut budget()
        )
        .unwrap_err()
        .code,
        "bridge_provenance"
    );
    let target = polygon([103., 100.], [113., 106.]);
    let mut cancelled = budget();
    cancelled.cancel();
    assert_eq!(
        fill::generate_bridges(
            &intent,
            &report,
            "model",
            c.bridge_layer,
            &target,
            &policy(),
            &d::Limits::default(),
            &mut cancelled
        )
        .unwrap_err()
        .code,
        "cancelled"
    );
}
