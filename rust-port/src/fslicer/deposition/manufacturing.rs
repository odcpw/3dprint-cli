//! Native provenance is derived from the verified FS01 source, independently of
//! path memberships. This first selector adapter supports axis-aligned plate
//! boxes only; it never substitutes an enclosing AABB for a rotated selector.
use super::*;
use crate::manufacturing as m;
use std::collections::BTreeSet;

pub fn manufacturing_bindings(
    source: &m::FrozenPlan,
    l: &Limits,
) -> Result<(Vec<ObjectIdentity>, FeatureSet), DepositionFailure> {
    super::limits(l)?;
    if source.request().declaration().features.len() > l.max_features
        || source.request().declaration().objects.len() > l.max_events
    {
        return Err(fail(
            "budget_exceeded",
            "Manufacturing object/feature budget exceeded.",
        ));
    }
    source.verify().map_err(|e| DepositionFailure {
        code: format!("manufacturing_{}", e.code),
        message: e.message,
        exit_code: e.exit_code,
        hint: e.hint,
    })?;
    bindings_verified(source, l)
}

/// Source parser storage ends before native geometry replay. Returned binding
/// storage is built only from the immutable in-memory declaration, separately
/// reserved here; parsed source documents do not escape source_stage.
pub(crate) fn manufacturing_bindings_with_budget(
    source: &m::FrozenPlan,
    l: &Limits,
    b: &mut crate::planar::WorkBudget,
) -> Result<(Vec<ObjectIdentity>, FeatureSet), DepositionFailure> {
    super::limits(l)?;
    if source.request().declaration().features.len() > l.max_features
        || source.request().declaration().objects.len() > l.max_events
    {
        return Err(fail(
            "budget_exceeded",
            "Manufacturing object/feature budget exceeded.",
        ));
    }
    let mut original = None;
    let checked = m::validation_reads::with_budget(
        source.request().declaration().resources.max_input_bytes,
        b,
        |b| {
            m::validation_reads::source_stage(source, b, || {
                if let Err(e) = source.verify() {
                    original = Some(DepositionFailure {
                        code: format!("manufacturing_{}", e.code),
                        message: e.message,
                        exit_code: e.exit_code,
                        hint: e.hint,
                    });
                    return Err(crate::planar::error(
                        "native_validation",
                        "Source validation failed",
                    ));
                }
                Ok(())
            })
        },
    );
    if let Err(e) = checked {
        if matches!(e.code.as_str(), "cancelled" | "resource_budget") {
            return Err(fail(&e.code, e.message));
        }
        return Err(original.unwrap_or_else(|| fail(&e.code, e.message)));
    }
    b.metadata(source).map_err(|e| fail(&e.code, e.message))?;
    bindings_verified(source, l)
}

fn bindings_verified(
    source: &m::FrozenPlan,
    l: &Limits,
) -> Result<(Vec<ObjectIdentity>, FeatureSet), DepositionFailure> {
    let request = source.request();
    let declaration = request.declaration();
    let mut objects: Vec<_> = declaration
        .objects
        .iter()
        .map(|o| ObjectIdentity {
            id: o.id.clone(),
            instance_id: o.instance_id.clone(),
            role: match o.role {
                m::ObjectRole::FinishedModel => ObjectRole::FinishedModel,
                m::ObjectRole::SacrificialPin => ObjectRole::SacrificialPin,
            },
            geometry_sha256: o.geometry.artifact.sha256.clone(),
        })
        .collect();
    objects.sort_by(|a, b| a.id.cmp(&b.id));
    let mut features = Vec::new();
    for feature in &declaration.features {
        let geometry = match &feature.mapping {
            m::FeatureMapping::Direct {
                geometry,
                selector: m::Selector::Bounds { .. },
            } => geometry,
            _ => {
                return Err(fail(
                    "unsupported_selector",
                    format!(
                        "Native feature {} needs an explicit supported plate-box selector; faces, saved selections, scene names and unresolved remesh cannot acquire invented coverage.",
                        feature.id
                    ),
                ));
            }
        };
        let mapped = request
            .mapped_bounds()
            .iter()
            .find(|b| b.feature_id == feature.id)
            .ok_or_else(|| {
                fail(
                    "lost_mapping",
                    format!("FS01 has no transformed bounds for {}.", feature.id),
                )
            })?;
        let min = std::array::from_fn(|axis| {
            mapped
                .plate_corners_mm
                .iter()
                .map(|p| p[axis])
                .fold(f64::INFINITY, f64::min)
        });
        let max = std::array::from_fn(|axis| {
            mapped
                .plate_corners_mm
                .iter()
                .map(|p| p[axis])
                .fold(f64::NEG_INFINITY, f64::max)
        });
        let mut corners = BTreeSet::new();
        for p in mapped.plate_corners_mm {
            let mut key = 0u8;
            for axis in 0..3 {
                if p[axis] == max[axis] {
                    key |= 1 << axis;
                } else if p[axis] != min[axis] {
                    return Err(fail(
                        "unsupported_selector",
                        format!(
                            "Feature {} is rotated/sheared in plate coordinates; axis-aligned coverage cannot faithfully represent it.",
                            feature.id
                        ),
                    ));
                }
            }
            corners.insert(key);
        }
        if corners.len() != 8 {
            return Err(fail(
                "unsupported_selector",
                "A degenerate transformed selector cannot establish volume coverage.",
            ));
        }
        let requirements: Vec<_> = declaration
            .requirements
            .iter()
            .filter(|r| r.feature_ids.contains(&feature.id))
            .collect();
        let openings: Vec<_> = requirements
            .iter()
            .filter(|r| matches!(r.criterion, m::Criterion::PreserveOpening { .. }))
            .collect();
        let contacts: Vec<_> = declaration
            .objects
            .iter()
            .flat_map(|o| o.pin_contacts.iter())
            .filter(|c| c.pin_feature == feature.id)
            .collect();
        let rule = if !openings.is_empty() {
            if !contacts.is_empty() {
                return Err(fail(
                    "conflicting_feature_semantics",
                    "One selector cannot simultaneously require sacrificial contact and forbidden material.",
                ));
            }
            let before_removal = openings.iter().any(|r| {
                matches!(
                    r.stage,
                    m::AcceptanceStage::DepositedPath | m::AcceptanceStage::AsPrinted
                )
            });
            CoverageRule::Empty {
                forbidden_roles: if before_removal {
                    vec![
                        ObjectRole::FinishedModel,
                        ObjectRole::SacrificialPin,
                        ObjectRole::GeneratedSupport,
                        ObjectRole::Auxiliary,
                    ]
                } else {
                    vec![ObjectRole::FinishedModel]
                },
            }
        } else if !contacts.is_empty() {
            if contacts.len() > l.max_features {
                return Err(fail(
                    "budget_exceeded",
                    "Contact association budget exceeded.",
                ));
            }
            let mut associations = Vec::with_capacity(contacts.len());
            for contact in &contacts {
                let model = declaration
                    .features
                    .iter()
                    .find(|f| f.id == contact.model_feature)
                    .ok_or_else(|| {
                        fail("contact_mismatch", "FS01 contact model feature is absent.")
                    })?;
                associations.push(ContactAssociation {
                    model_object_id: model.object_id.clone(),
                    model_feature_id: model.id.clone(),
                });
            }
            associations.sort_by(|a, z| {
                a.model_object_id
                    .cmp(&z.model_object_id)
                    .then(a.model_feature_id.cmp(&z.model_feature_id))
            });
            if associations.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(fail(
                    "contact_mismatch",
                    "Duplicate model contact association on one selector.",
                ));
            }
            if associations.len() == 1 {
                let model = associations.pop().unwrap();
                CoverageRule::SacrificialContact {
                    model_object_id: model.model_object_id,
                    model_feature_id: model.model_feature_id,
                    minimum_path_mm: 0.0,
                }
            } else {
                CoverageRule::SacrificialContacts {
                    associations,
                    minimum_path_mm: 0.0,
                }
            }
        } else if requirements.iter().any(|r| {
            matches!(
                r.criterion,
                m::Criterion::Dimension { .. } | m::Criterion::NominalDimension { .. }
            )
        }) {
            // Presence is necessary, not dimensional fit qualification. The full
            // numerical interval and its origin remain authoritative in FS01.
            CoverageRule::Model {
                minimum_path_mm: 0.0,
            }
        } else {
            CoverageRule::Region
        };
        features.push(FeatureSelector {
            id: feature.id.clone(),
            object_id: feature.object_id.clone(),
            geometry_sha256: geometry.artifact.sha256.clone(),
            bounds: BoundsMm {
                min: PointMm(min),
                max: PointMm(max),
            },
            rule,
        });
    }
    features.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((objects, FeatureSet { features }))
}

#[cfg(test)]
mod source_budget_precedence {
    use super::*;
    #[test]
    fn partial_real_source_read_reaches_native_resource_exit_one() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/manufacturing/example");
        let request =
            serde_json::from_slice(&std::fs::read(dir.join("request.json")).unwrap()).unwrap();
        let frozen = m::freeze(&dir, request).unwrap();
        let m::WorkspaceSource::Engineered { brief, .. } = &frozen.request().declaration().source
        else {
            panic!("retained engineered example")
        };
        let first = std::fs::metadata(&brief.path).unwrap().len() + 1;
        let mut b =
            crate::planar::WorkBudget::new(&frozen.request().declaration().resources).unwrap();
        let mut failure = None;
        assert!(
            m::validation_reads::with_limit(first, || {
                failure = Some(
                    manufacturing_bindings_with_budget(&frozen, &Limits::default(), &mut b)
                        .unwrap_err(),
                );
            })
            .is_err()
        );
        let error = failure.unwrap();
        assert_eq!(error.code, "resource_budget");
        assert_eq!(error.exit_code, 1);
        assert_eq!(
            fail("cancelled", "cancelled during native validation").exit_code,
            130
        );
    }
}
