//! Regression for producer-to-foundation reconciliation, using a complete
//! retained native path and its original source-generated foundation witness.
//! Archive decoding here is a helper test, not current source requalification.
use super::*;

fn budget() -> p::WorkBudget {
    p::WorkBudget::new(&m::ResourceBudget {
        memory_bytes: 64 * 1024 * 1024,
        max_input_bytes: 16 * 1024 * 1024,
        wall_time_seconds: 30,
        max_candidates: 1,
    })
    .unwrap()
}
fn case() -> (d::NativePath, d::PlateBindings, f::FoundationReport) {
    let archive: scheduling::NativeSchedule = serde_json::from_slice(include_bytes!(
        "../../../tests/fixtures/fslicer_canonical/full50-native-schedule.json"
    ))
    .unwrap();
    let d::ScheduleSource::Native { intent } = &archive.schedule.source else {
        panic!()
    };
    let witness = archive
        .foundation
        .models
        .iter()
        .find(|w| {
            matches!(
                w.classification,
                f::FoundationClass::BedFounded | f::FoundationClass::SelfSupported { .. }
            )
        })
        .unwrap()
        .clone();
    let path = intent.paths[&witness.path_id].clone();
    assert_eq!(m::canonical_hash(&path).unwrap(), witness.path_sha256);
    let scope = |local: &str| format!("7:3:abc/x/{local}");
    let row = |local: &str| {
        (
            scope(local),
            d::LocalIdentity {
                instance: "3:abc/x".into(),
                local: local.into(),
            },
        )
    };
    let ids = d::PlateBindings {
        paths: BTreeMap::from([row(&path.id)]),
        objects: BTreeMap::from([row(&path.object_id)]),
        features: path
            .memberships
            .iter()
            .flatten()
            .map(|m| row(&m.feature_id))
            .collect(),
        source_instances: BTreeMap::new(),
    };
    // Independent expected forward mapping, leaving every actual geometry,
    // bead, stratum and desired-volume field from the retained producer intact.
    let mut expected = path.clone();
    expected.id = scope(&path.id);
    expected.object_id = scope(&path.object_id);
    for membership in expected.memberships.iter_mut().flatten() {
        membership.feature_id = scope(&membership.feature_id);
    }
    let digest = m::canonical_hash(&expected).unwrap();
    let mut report = archive.foundation;
    let mut witness = witness;
    witness.path_id = expected.id;
    witness.object_id = expected.object_id;
    witness.path_sha256 = digest;
    report.models = vec![witness];
    report.pins.clear();
    (path, ids, report)
}
#[test]
fn scoped_generated_geometry_discharge_and_retained_gate_charge() {
    let (path, ids, report) = case();
    let mut b = budget();
    let mut gates = Vec::new();
    retain_unclassified_generated_paths(
        std::iter::once((&path, "pending actual foundation")),
        Some(("3:abc/x", &ids)),
        &report,
        &mut gates,
        &mut b,
    )
    .unwrap();
    assert!(gates.is_empty());

    let mut changed_product = path.clone();
    changed_product.points[0].0[0] += 0.125;
    // The witness remains bound to the original (merged) path. Matching its ID
    // is insufficient when the actual generated product has changed geometry.
    retain_unclassified_generated_paths(
        std::iter::once((&changed_product, "pending actual foundation")),
        Some(("3:abc/x", &ids)),
        &report,
        &mut gates,
        &mut b,
    )
    .unwrap();
    assert_eq!(gates.len(), 1);
    assert_eq!(gates[0].code, "foundation_unclassified");
    assert!(gates[0].message.starts_with(&report.models[0].path_id));
}
#[test]
fn late_invalid_producer_drops_pending_gate_and_its_storage_together() {
    let (mut path, ids, report) = case();
    path.points[0].0[0] += 0.125;
    let mut alien = path.clone();
    alien.id.push_str("-not-an-original-generated-path");
    let mut b = budget();
    let before = b.available_bytes().unwrap();
    let mut gates = vec![Gate::new("existing", "existing", "retained by caller")];
    let old = serde_json::to_vec(&gates).unwrap();
    let e = retain_unclassified_generated_paths(
        [(&path, "pending"), (&alien, "pending")].into_iter(),
        Some(("3:abc/x", &ids)),
        &report,
        &mut gates,
        &mut b,
    )
    .unwrap_err();
    assert_eq!(e.code, "plate_identity");
    assert_eq!(serde_json::to_vec(&gates).unwrap(), old);
    assert_eq!(b.available_bytes().unwrap(), before);
}
