//! Independent FM04 adversarial fixtures: intersection pairs (Sol3 API, wave2-sol3-api.md)
//! and aggregate topology/shell checks (Opus1 check_asset, wave2-opus1-api.md, read
//! strictly through common::bind). Every expected pair/verdict is specified by hand
//! below; none is derived from the implementation. Scratch; root integrates.
#[path = "modeller_common/mod.rs"]
mod common;

use common::bind::{
    all_clear, check_scoped, check_with, count, faces, reason, section_clear, shells, status,
};
use common::{
    TETRA_POSITIONS, TETRA_TRIANGLES, asset, box_positions, box_triangles, mesh, scale_translate,
    single, soup, tetra_mesh, translate,
};
use serde_json::Value;
use std::sync::{Arc, atomic::AtomicBool};
use threedp_rs::modeller::check::ShellScope;
use threedp_rs::modeller::intersection::{
    IntersectionOptions, IntersectionScope, IntersectionStatus, PairKind, check_intersections,
    classify_pair,
};
use threedp_rs::modeller::mesh::{IDENTITY, Mesh, ModelAsset};
use threedp_rs::modeller::spatial::{FaceRef, SpatialIndex, SpatialLimits, WorldTriangle};

fn tri(object: usize, face: usize, positions: [[f64; 3]; 3]) -> WorldTriangle {
    WorldTriangle {
        face: FaceRef {
            object,
            mesh: 0,
            face,
        },
        positions,
    }
}

fn kind(a: [[f64; 3]; 3], b: [[f64; 3]; 3], tolerance: f64) -> PairKind {
    classify_pair(&tri(0, 0, a), &tri(0, 1, b), tolerance)
        .expect("valid pair")
        .kind
}

const BIG: [[f64; 3]; 3] = [[0.0, 0.0, 0.0], [30.0, 0.0, 0.0], [0.0, 30.0, 0.0]];
const SMALL: [[f64; 3]; 3] = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]];

// ================================================================= pair classification

#[test]
fn separated_crossing_and_coplanar_pairs_are_classified() {
    let lifted = [[0.0, 0.0, 1.0], [30.0, 0.0, 1.0], [0.0, 30.0, 1.0]];
    assert!(matches!(kind(BIG, lifted, 0.0), PairKind::Disjoint));
    // Crosses z = 0 on the segment (2,2)-(16/3,16/3), inside BIG.
    let piercing = [[2.0, 2.0, -5.0], [2.0, 2.0, 5.0], [6.0, 6.0, -1.0]];
    assert!(matches!(kind(BIG, piercing, 0.0), PairKind::ProperCrossing));
    let overlapping = [[5.0, 5.0, 0.0], [15.0, 5.0, 0.0], [5.0, 15.0, 0.0]];
    assert!(matches!(
        kind(BIG, overlapping, 0.0),
        PairKind::CoplanarOverlap
    ));
    assert!(
        matches!(kind(SMALL, SMALL, 0.0), PairKind::CoplanarOverlap),
        "an exact duplicate overlaps"
    );
}

#[test]
fn shared_boundaries_are_benign_only_without_improper_overlap() {
    // Coplanar neighbours across the edge (10,0)-(0,10): a proper shared edge.
    let neighbour = [[10.0, 0.0, 0.0], [0.0, 10.0, 0.0], [10.0, 10.0, 0.0]];
    assert!(matches!(
        kind(SMALL, neighbour, 0.0),
        PairKind::SharedBoundary
    ));
    // Non-coplanar neighbours (two tetra faces sharing edge (0,0,0)-(10,0,0)).
    let wall = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]];
    assert!(matches!(kind(SMALL, wall, 0.0), PairKind::SharedBoundary));
    // Folded 180°: shares edge (0,0)-(10,0) and its apex (4,4) lies inside SMALL.
    let folded = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [4.0, 4.0, 0.0]];
    assert!(matches!(
        kind(SMALL, folded, 0.0),
        PairKind::CoplanarOverlap
    ));
    // Shares only the origin, yet pierces BIG along (0,0,0)-(10,10,0).
    let spike = [[0.0, 0.0, 0.0], [10.0, 10.0, -10.0], [10.0, 10.0, 10.0]];
    assert!(matches!(kind(BIG, spike, 0.0), PairKind::ProperCrossing));
}

#[test]
fn touching_and_near_contacts_are_never_disjoint() {
    // Vertex (5,5,0) rests on BIG's interior; the rest lies below.
    let vertex_touch = [[5.0, 5.0, 0.0], [0.0, 5.0, -5.0], [5.0, 0.0, -5.0]];
    assert!(matches!(
        kind(BIG, vertex_touch, 0.0),
        PairKind::Contact | PairKind::Unresolved
    ));
    // Edge (5,5,0)-(10,5,0) lies in BIG's interior; the apex lies below.
    let edge_touch = [[5.0, 5.0, 0.0], [10.0, 5.0, 0.0], [7.0, 5.0, -5.0]];
    assert!(matches!(
        kind(BIG, edge_touch, 0.0),
        PairKind::Contact | PairKind::Unresolved
    ));
    // A 1e-9 mm gap inside a 1e-6 mm contact tolerance is contact, not clearance.
    let hovering = [[5.0, 5.0, 1e-9], [0.0, 5.0, 5.0], [5.0, 0.0, 5.0]];
    assert!(matches!(
        kind(BIG, hovering, 1e-6),
        PairKind::Contact | PairKind::Unresolved
    ));
    // The same shape 1 mm up with zero tolerance is genuinely separated.
    let clear = [[5.0, 5.0, 1.0], [0.0, 5.0, 6.0], [5.0, 0.0, 6.0]];
    assert!(matches!(kind(BIG, clear, 0.0), PairKind::Disjoint));
}

#[test]
fn degenerate_pairs_and_invalid_tolerances_are_not_classified_clean() {
    let collinear = [[1.0, 1.0, 0.0], [2.0, 2.0, 0.0], [3.0, 3.0, 0.0]];
    assert!(matches!(kind(BIG, collinear, 0.0), PairKind::Unresolved));
    let point = [[5.0, 5.0, 0.0]; 3];
    assert!(matches!(kind(BIG, point, 0.0), PairKind::Unresolved));
    for t in [-1.0, f64::NAN, f64::INFINITY] {
        assert!(
            classify_pair(&tri(0, 0, BIG), &tri(0, 1, SMALL), t).is_err(),
            "tolerance {t}"
        );
    }
}

// ================================================================= whole-asset intersections

fn intersections(
    a: &ModelAsset,
    scope: IntersectionScope,
) -> threedp_rs::modeller::intersection::IntersectionReport {
    let index = SpatialIndex::build(a, &SpatialLimits::default()).expect("index");
    let options = IntersectionOptions {
        scope,
        ..IntersectionOptions::default()
    };
    check_intersections(&index, &options).expect("report")
}

fn example_faces(
    r: &threedp_rs::modeller::intersection::IntersectionReport,
) -> Vec<(usize, usize)> {
    let mut f: Vec<(usize, usize)> = r
        .examples
        .iter()
        .flat_map(|p| {
            [
                (p.first.object, p.first.face),
                (p.second.object, p.second.face),
            ]
        })
        .collect();
    f.sort_unstable();
    f.dedup();
    f
}

/// Outer box [0,30]³ outward plus an inward cavity [10,20]³ in one mesh.
fn box_with_cavity(cavity_outward: bool) -> Mesh {
    let mut positions = box_positions([0.0; 3], [30.0; 3]);
    positions.extend(box_positions([10.0; 3], [20.0; 3]));
    let mut triangles = box_triangles(0, true);
    triangles.extend(box_triangles(8, cavity_outward));
    mesh("box-cavity", positions, triangles)
}

/// Tetra A at the origin plus its point reflection B through the origin (outward),
/// sharing only vertex 0: a bow-tie vertex with every edge still two-faced.
fn bowtie(shared_index: bool) -> Mesh {
    let mut positions = TETRA_POSITIONS.to_vec();
    let base = if shared_index { 3 } else { 4 };
    if !shared_index {
        positions.push([0.0, 0.0, 0.0]);
    }
    positions.extend(TETRA_POSITIONS[1..].iter().map(|p| p.map(|c| -c)));
    let mut triangles = TETRA_TRIANGLES.to_vec();
    // Point reflection reverses orientation; swap two corners to stay outward.
    let remap = |i: u32| {
        if i == 0 {
            if shared_index { 0 } else { 4 }
        } else {
            base + i
        }
    };
    triangles.extend(
        TETRA_TRIANGLES
            .iter()
            .map(|&[a, b, c]| [remap(a), remap(c), remap(b)]),
    );
    mesh("bowtie", positions, triangles)
}

#[test]
fn valid_shells_and_cavity_have_no_intersections_with_full_coverage() {
    let r = intersections(&single(tetra_mesh("t")), IntersectionScope::AllObjects);
    assert!(matches!(r.status, IntersectionStatus::Completed), "{r:?}");
    assert!(r.coverage_complete && r.intersecting_pairs == 0 && r.unresolved_pairs == 0);
    // Every pair of the four faces shares exactly one edge.
    assert_eq!(r.shared_boundary_pairs, 6);
    assert_eq!(r.triangle_count, 4);

    let r = intersections(
        &single(box_with_cavity(false)),
        IntersectionScope::AllObjects,
    );
    assert!(matches!(r.status, IntersectionStatus::Completed), "{r:?}");
    assert_eq!((r.intersecting_pairs, r.unresolved_pairs), (0, 0));

    let apart = asset(
        vec![tetra_mesh("t")],
        vec![("a", 0, IDENTITY), ("b", 0, translate([100.0, 0.0, 0.0]))],
    );
    let r = intersections(&apart, IntersectionScope::AllObjects);
    assert!(
        matches!(r.status, IntersectionStatus::Completed) && r.intersecting_pairs == 0,
        "{r:?}"
    );

    // A bow-tie touches only at a shared vertex: a topology defect, not an improper crossing.
    let r = intersections(&single(bowtie(true)), IntersectionScope::AllObjects);
    assert_eq!(r.intersecting_pairs, 0, "{r:?}");

    // Signed zero must not invent separate geometry.
    let mut negzero = soup(&tetra_mesh("t"));
    for p in negzero.positions.iter_mut() {
        for c in p.iter_mut() {
            if *c == 0.0 {
                *c = -0.0;
            }
        }
    }
    let r = intersections(&single(negzero), IntersectionScope::AllObjects);
    assert!(
        matches!(r.status, IntersectionStatus::Completed) && r.intersecting_pairs == 0,
        "{r:?}"
    );
}

#[test]
fn duplicate_folded_and_piercing_faces_fail_with_located_pairs() {
    let mut dup = tetra_mesh("dup");
    dup.triangles.push([1, 2, 3]);
    dup.face_materials.push(None);
    let r = intersections(&single(dup), IntersectionScope::AllObjects);
    assert!(matches!(r.status, IntersectionStatus::Failed), "{r:?}");
    assert!(
        r.examples
            .iter()
            .any(|p| matches!(p.kind, PairKind::CoplanarOverlap)
                && [p.first.face, p.second.face].contains(&3)
                && [p.first.face, p.second.face].contains(&4))
    );

    let folded = mesh(
        "folded",
        vec![
            [0.0, 0.0, 0.0],
            [10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [4.0, 4.0, 0.0],
        ],
        vec![[0, 1, 2], [1, 0, 3]],
    );
    let r = intersections(&single(folded), IntersectionScope::AllObjects);
    assert!(matches!(r.status, IntersectionStatus::Failed), "{r:?}");
    assert_eq!(example_faces(&r), vec![(0, 0), (0, 1)]);

    let spike = mesh(
        "spike",
        vec![
            [0.0, 0.0, 0.0],
            [30.0, 0.0, 0.0],
            [0.0, 30.0, 0.0],
            [10.0, 10.0, -10.0],
            [10.0, 10.0, 10.0],
        ],
        vec![[0, 1, 2], [0, 3, 4]],
    );
    let r = intersections(&single(spike), IntersectionScope::AllObjects);
    assert!(matches!(r.status, IntersectionStatus::Failed), "{r:?}");
    assert_eq!(example_faces(&r), vec![(0, 0), (0, 1)]);
}

#[test]
fn cross_object_overlap_is_explicit_under_every_scope() {
    // The second instance overlaps the first: B's base z = 2 plane cuts A's slanted face.
    let a = asset(
        vec![tetra_mesh("t")],
        vec![("a", 0, IDENTITY), ("b", 0, translate([2.0, 2.0, 2.0]))],
    );
    let all = intersections(&a, IntersectionScope::AllObjects);
    assert!(matches!(all.status, IntersectionStatus::Failed), "{all:?}");
    assert!(
        all.examples
            .iter()
            .any(|p| p.first.object != p.second.object)
    );
    let cross = intersections(&a, IntersectionScope::CrossObjects);
    assert!(matches!(cross.status, IntersectionStatus::Failed));
    let within = intersections(&a, IntersectionScope::WithinObjects);
    // Each tetra alone is clean, but the report must say it excluded cross-object pairs.
    assert!(
        matches!(within.scope, IntersectionScope::WithinObjects),
        "{within:?}"
    );
    assert_eq!(within.intersecting_pairs, 0);
}

#[test]
fn tangency_budget_and_cancellation_are_never_completed() {
    // Tetra B's apex (2,2,0) rests on tetra A's base face z = 0; B lies below.
    let mut positions = TETRA_POSITIONS.to_vec();
    positions.extend([
        [2.0, 2.0, 0.0],
        [0.0, 0.0, -10.0],
        [6.0, 0.0, -10.0],
        [0.0, 6.0, -10.0],
    ]);
    let mut triangles = TETRA_TRIANGLES.to_vec();
    // B: apex 4 above base 5,6,7; outward: base faces -Z.
    // Outward, hand-checked: base (0,0,-36); sides (0,-60,12), (60,60,12), (-60,0,12).
    triangles.extend([[5, 7, 6], [4, 5, 6], [4, 6, 7], [4, 7, 5]]);
    let touching = single(mesh("touch", positions, triangles));
    let r = intersections(&touching, IntersectionScope::AllObjects);
    assert!(
        !matches!(r.status, IntersectionStatus::Completed),
        "point contact reported clean: {r:?}"
    );

    let cavity = single(box_with_cavity(false));
    let index = SpatialIndex::build(&cavity, &SpatialLimits::default()).unwrap();
    let starved = IntersectionOptions {
        limits: SpatialLimits {
            max_candidate_tests: 1,
            ..SpatialLimits::default()
        },
        ..IntersectionOptions::default()
    };
    match check_intersections(&index, &starved) {
        Ok(r) => {
            assert!(
                !matches!(r.status, IntersectionStatus::Completed) && !r.coverage_complete,
                "{r:?}"
            );
            assert!(
                r.stop_reason.as_deref().is_some_and(|s| !s.is_empty()),
                "untyped stop: {r:?}"
            );
        }
        Err(e) => assert_eq!(
            e.code, "spatial_budget_exceeded",
            "unrelated refusal: {}",
            e.message
        ),
    }
    let cancelled = IntersectionOptions {
        limits: SpatialLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..SpatialLimits::default()
        },
        ..IntersectionOptions::default()
    };
    match check_intersections(&index, &cancelled) {
        Ok(r) => {
            assert!(
                !matches!(r.status, IntersectionStatus::Completed) && !r.coverage_complete,
                "{r:?}"
            );
            assert!(
                r.stop_reason.as_deref().is_some_and(|s| !s.is_empty()),
                "untyped stop: {r:?}"
            );
        }
        Err(e) => assert_eq!(
            e.code, "spatial_cancelled",
            "unrelated refusal: {}",
            e.message
        ),
    }
}

// ================================================================= aggregate checks (Opus1)

fn scope_of(r: &Value) -> String {
    r["scope"]
        .as_str()
        .unwrap_or_else(|| panic!("report scope missing: {r}"))
        .to_ascii_lowercase()
}

fn inventory(r: &Value, field: &str) -> u64 {
    r["inventory"][field]
        .as_u64()
        .unwrap_or_else(|| panic!("inventory.{field} missing: {r}"))
}

/// A budget or cancellation stop: verdict incomplete, the named section unchecked with a
/// typed reason and short coverage. An unrelated failure or a missing field cannot pass.
fn assert_budget_stop(r: &Value, name: &str) {
    assert!(!all_clear(r), "{r:#}");
    assert_eq!(
        r["verdict"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("incomplete"),
        "{r:#}"
    );
    assert_eq!(status(r, name), "unchecked", "{name}: {r:#}");
    assert_eq!(
        count(r, name, "findings"),
        0,
        "a budget stop is not a demonstrated defect: {r:#}"
    );
    let why = reason(r, name).to_ascii_lowercase();
    assert!(
        ["budget", "limit", "exceed", "max_", "cancel"]
            .iter()
            .any(|k| why.contains(k)),
        "{name} reason is not a typed budget/cancellation stop: {why:?}"
    );
    assert!(
        count(r, name, "covered") < count(r, name, "total") || count(r, name, "inconclusive") > 0,
        "{name} claims full coverage despite stopping: {r:#}"
    );
}

#[test]
fn valid_shells_and_intended_cavity_are_all_clear_with_full_coverage() {
    let r = check_scoped(&single(tetra_mesh("t")), ShellScope::PerObject);
    assert!(all_clear(&r), "{r:#}");
    assert_eq!(scope_of(&r), "per_object");
    let inv = [
        "triangles",
        "vertices",
        "edges",
        "components",
        "closed_shells",
        "excluded_degenerate_faces",
    ];
    assert_eq!(inv.map(|f| inventory(&r, f)), [4, 4, 6, 1, 1, 0]);

    // STL-style soup: exact-position identity reproduces the same 4 vertices and 6 edges.
    let r = check_scoped(&single(soup(&tetra_mesh("t"))), ShellScope::PerObject);
    assert!(all_clear(&r), "{r:#}");
    assert_eq!(inv.map(|f| inventory(&r, f)), [4, 4, 6, 1, 1, 0]);

    // Outer [0,30]³ outward (27000 mm³) with an inward [10,20]³ cavity (-1000 mm³) nested once.
    let r = check_scoped(&single(box_with_cavity(false)), ShellScope::PerObject);
    assert!(all_clear(&r), "{r:#}");
    assert_eq!(inv.map(|f| inventory(&r, f)), [24, 16, 36, 2, 2, 0]);
    let s = shells(&r);
    assert_eq!(s.len(), 2, "{r:#}");
    assert_eq!((s[0].0, s[0].1.as_str(), s[0].2), (true, "outward", 0));
    assert_eq!((s[1].0, s[1].1.as_str(), s[1].2), (true, "inward", 1));
    assert!(
        (s[0].3 - 27000.0).abs() < 1e-6 && (s[1].3 + 1000.0).abs() < 1e-6,
        "{s:?}"
    );
}

#[test]
fn cross_object_cavity_is_valid_only_in_the_explicit_world_scope() {
    let outer = mesh(
        "outer",
        box_positions([0.0; 3], [30.0; 3]),
        box_triangles(0, true),
    );
    let inner = mesh(
        "cavity",
        box_positions([10.0; 3], [20.0; 3]),
        box_triangles(0, false),
    );
    let a = asset(
        vec![outer, inner],
        vec![("outer", 0, IDENTITY), ("cavity", 1, IDENTITY)],
    );

    let world = check_scoped(&a, ShellScope::World);
    assert_eq!(scope_of(&world), "world");
    assert!(all_clear(&world), "{world:#}");
    let s = shells(&world);
    assert_eq!(
        s.iter().map(|x| (x.1.as_str(), x.2)).collect::<Vec<_>>(),
        vec![("outward", 0), ("inward", 1)]
    );

    // Per object, the cavity is a lone inside-out shell; nesting across objects is not evaluated.
    let per = check_scoped(&a, ShellScope::PerObject);
    assert_eq!(scope_of(&per), "per_object");
    assert!(!all_clear(&per), "{per:#}");
    assert_ne!(status(&per, "shell_orientation"), "completed", "{per:#}");

    // Disjoint instances are clear in both scopes.
    let apart = asset(
        vec![tetra_mesh("t")],
        vec![("a", 0, IDENTITY), ("b", 0, translate([100.0, 0.0, 0.0]))],
    );
    assert!(all_clear(&check_scoped(&apart, ShellScope::World)));
    assert!(all_clear(&check_scoped(&apart, ShellScope::PerObject)));
}

#[test]
fn wrongly_oriented_cavity_inside_out_and_mirrored_shells_fail_orientation_only() {
    let r = check_scoped(&single(box_with_cavity(true)), ShellScope::PerObject);
    assert_eq!(status(&r, "shell_orientation"), "failed", "{r:#}");
    assert!(
        section_clear(&r, "winding_coherence"),
        "each shell is coherent: {r:#}"
    );
    // Faces 12..23 are the cavity's; only they may be named.
    let f = faces(&r, "shell_orientation");
    assert!(
        !f.is_empty()
            && f.iter()
                .all(|&(o, face)| o == 0 && (12..24).contains(&face)),
        "{f:?}"
    );

    let mut inside_out = tetra_mesh("inv");
    inside_out.triangles.iter_mut().for_each(|t| t.swap(1, 2));
    let r = check_scoped(&single(inside_out), ShellScope::PerObject);
    assert_eq!(status(&r, "shell_orientation"), "failed", "{r:#}");
    assert!(section_clear(&r, "winding_coherence"), "{r:#}");

    // A mirrored placement (det < 0) turns an outward mesh inside out in world space.
    let mirrored = asset(
        vec![tetra_mesh("t")],
        vec![("m", 0, scale_translate([-1.0, 1.0, 1.0], [0.0; 3]))],
    );
    let r = check_scoped(&mirrored, ShellScope::PerObject);
    assert_eq!(status(&r, "shell_orientation"), "failed", "{r:#}");
}

#[test]
fn bowtie_vertex_is_found_by_index_and_by_exact_position() {
    for shared_index in [true, false] {
        let r = check_scoped(&single(bowtie(shared_index)), ShellScope::PerObject);
        assert_eq!(
            status(&r, "nonmanifold_vertices"),
            "failed",
            "shared_index={shared_index}: {r:#}"
        );
        assert!(
            section_clear(&r, "nonmanifold_edges"),
            "every edge has two faces: {r:#}"
        );
        assert!(section_clear(&r, "boundary_edges"), "{r:#}");
        assert!(!all_clear(&r));
    }
}

#[test]
fn open_flipped_duplicate_and_degenerate_faces_are_located() {
    // Removing face 3 leaves boundary edges 1-2, 1-3, 2-3 on faces 0, 1 and 2.
    let mut open = tetra_mesh("open");
    open.triangles.pop();
    open.face_materials.pop();
    let r = check_scoped(&single(open), ShellScope::PerObject);
    assert_eq!(status(&r, "boundary_edges"), "failed");
    let unit = common::bind::section(&r, "boundary_edges")["unit"]
        .as_str()
        .map(str::to_ascii_lowercase);
    let expected = match unit.as_deref() {
        Some("edges") => 3,
        Some("loops") => 1,
        other => panic!("boundary_edges unit {other:?} not handled: {r:#}"),
    };
    assert_eq!(count(&r, "boundary_edges", "findings"), expected, "{r:#}");
    assert_eq!(faces(&r, "boundary_edges"), vec![(0, 0), (0, 1), (0, 2)]);
    assert_ne!(
        status(&r, "shell_orientation"),
        "completed",
        "an open shell has no orientation verdict"
    );

    let mut flipped = tetra_mesh("flip");
    flipped.triangles[3].swap(1, 2);
    let r = check_scoped(&single(flipped), ShellScope::PerObject);
    assert_eq!(status(&r, "winding_coherence"), "failed");
    assert!(faces(&r, "winding_coherence").contains(&(0, 3)), "{r:#}");

    let mut dup = tetra_mesh("dup");
    dup.triangles.push([1, 2, 3]);
    dup.face_materials.push(None);
    let r = check_scoped(&single(dup), ShellScope::PerObject);
    assert_eq!(status(&r, "duplicate_faces"), "failed");
    assert_eq!(faces(&r, "duplicate_faces"), vec![(0, 3), (0, 4)]);
    assert_eq!(status(&r, "nonmanifold_edges"), "failed");
    assert_ne!(status(&r, "intersections"), "completed");

    let mut sliver = tetra_mesh("sliver");
    sliver.positions.push([20.0, 0.0, 0.0]);
    sliver.positions.push([30.0, 0.0, 0.0]);
    sliver.triangles.push([1, 4, 5]); // collinear on the x axis
    sliver.face_materials.push(None);
    let r = check_scoped(&single(sliver), ShellScope::PerObject);
    assert_eq!(status(&r, "degenerate_faces"), "failed");
    assert_eq!(faces(&r, "degenerate_faces"), vec![(0, 4)]);
    // Root arbitration (wave 2): excluded_degenerate_faces counts faces actually removed from
    // edge topology, not every zero-area finding. This corrects my pre-execution assumption
    // (it was 1 here). The geometric requirement is unchanged: the zero-area face stays located.
    // A collinear face with three distinct positions stays in edge topology: 4 + 2 vertices,
    // 6 tetra edges + 1-4, 4-5, 5-1, and those three new edges each bound one face.
    let inv = ["vertices", "edges", "excluded_degenerate_faces"];
    assert_eq!(inv.map(|f| inventory(&r, f)), [6, 9, 0], "{r:#}");
    assert_eq!(status(&r, "boundary_edges"), "failed");
    let unit = common::bind::section(&r, "boundary_edges")["unit"]
        .as_str()
        .map(str::to_ascii_lowercase);
    let expected = match unit.as_deref() {
        Some("edges") => 3,
        Some("loops") => 1, // 1-4-5-1 is one loop
        other => panic!("boundary_edges unit {other:?} not handled: {r:#}"),
    };
    assert_eq!(count(&r, "boundary_edges", "findings"), expected, "{r:#}");

    // Control: face [1,1,2] repeats a vertex index, so it has no edge of its own and is
    // excluded. The closed tetra's topology is unchanged: 4 vertices, 6 edges, no boundary.
    let mut repeated = tetra_mesh("repeated");
    repeated.triangles.push([1, 1, 2]);
    repeated.face_materials.push(None);
    let r = check_scoped(&single(repeated), ShellScope::PerObject);
    assert_eq!(status(&r, "degenerate_faces"), "failed");
    assert_eq!(faces(&r, "degenerate_faces"), vec![(0, 4)]);
    assert_eq!(inv.map(|f| inventory(&r, f)), [4, 6, 1], "{r:#}");
    assert!(
        section_clear(&r, "boundary_edges"),
        "an excluded face must add no edges: {r:#}"
    );

    // Same control by exact position (the published PerObject vertex identity): new index 4
    // duplicates vertex 1's position, so [1,4,2] repeats a position and must match [1,1,2].
    // With -0.0 the identity must also hold (signed zero does not invent a vertex).
    for y in [0.0, -0.0] {
        let mut aliased = tetra_mesh("aliased");
        aliased.positions.push([10.0, y, 0.0]);
        aliased.triangles.push([1, 4, 2]);
        aliased.face_materials.push(None);
        let r = check_scoped(&single(aliased), ShellScope::PerObject);
        assert_eq!(faces(&r, "degenerate_faces"), vec![(0, 4)], "{r:#}");
        assert_eq!(inv.map(|f| inventory(&r, f)), [4, 6, 1], "{r:#}");
        assert!(section_clear(&r, "boundary_edges"), "{r:#}");
    }
}

#[test]
fn overlap_and_point_contact_fail_or_remain_unchecked_in_the_intersections_section() {
    let overlapping = asset(
        vec![tetra_mesh("t")],
        vec![("a", 0, IDENTITY), ("b", 0, translate([2.0, 2.0, 2.0]))],
    );
    let r = check_scoped(&overlapping, ShellScope::PerObject);
    assert_eq!(status(&r, "intersections"), "failed", "{r:#}");
    assert!(
        faces(&r, "intersections").iter().any(|&(o, _)| o == 1),
        "cross-object pair located: {r:#}"
    );
    assert!(!all_clear(&r));

    let mut positions = TETRA_POSITIONS.to_vec();
    positions.extend([
        [2.0, 2.0, 0.0],
        [0.0, 0.0, -10.0],
        [6.0, 0.0, -10.0],
        [0.0, 6.0, -10.0],
    ]);
    let mut triangles = TETRA_TRIANGLES.to_vec();
    // Outward, hand-checked: base (0,0,-36); sides (0,-60,12), (60,60,12), (-60,0,12).
    triangles.extend([[5, 7, 6], [4, 5, 6], [4, 6, 7], [4, 7, 5]]);
    let r = check_scoped(
        &single(mesh("touch", positions, triangles)),
        ShellScope::PerObject,
    );
    assert_ne!(status(&r, "intersections"), "completed", "{r:#}");
    assert!(!all_clear(&r));
}

#[test]
fn exhausted_budgets_cancellation_and_skipped_intersections_are_incomplete() {
    let cavity = single(box_with_cavity(false));
    // Nesting needs winding/containment visits.
    let r = check_with(&cavity, |o| o.limits.max_containment_visits = 1);
    assert_budget_stop(&r, "shell_orientation");

    let r = check_with(&cavity, |o| {
        o.intersections = Some(IntersectionOptions {
            limits: SpatialLimits {
                max_candidate_tests: 1,
                ..SpatialLimits::default()
            },
            ..IntersectionOptions::default()
        })
    });
    assert_budget_stop(&r, "intersections");

    // Not requesting intersections cannot leave the section looking completed.
    let r = check_with(&cavity, |o| o.intersections = None);
    assert_eq!(status(&r, "intersections"), "unchecked", "{r:#}");
    assert!(!all_clear(&r));

    let r = check_with(&cavity, |o| o.limits.max_triangles = 1);
    assert!(!all_clear(&r), "{r:#}");
    assert_eq!(
        r["verdict"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("incomplete")
    );

    let r = check_with(&cavity, |o| {
        o.limits.cancellation = Some(Arc::new(AtomicBool::new(true)))
    });
    assert!(!all_clear(&r), "{r:#}");
    assert_eq!(
        r["verdict"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("incomplete")
    );
}
