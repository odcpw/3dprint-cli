//! Bijective ownership and independent local replay for a single plate intent.
use super::*;
use crate::{native_plate as plate, planar as p};
use std::collections::BTreeMap;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalIdentity {
    pub instance: String,
    pub local: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlateBindings {
    pub objects: BTreeMap<String, LocalIdentity>,
    pub features: BTreeMap<String, LocalIdentity>,
    pub source_instances: BTreeMap<String, LocalIdentity>,
    pub paths: BTreeMap<String, LocalIdentity>,
}
fn convert(e: p::PlanarError) -> DepositionFailure {
    fail(&e.code, e.message)
}
fn document_limit(
    value: &impl Serialize,
    limit: u64,
    b: &mut p::WorkBudget,
) -> Result<(), DepositionFailure> {
    struct Count<'a> {
        bytes: u64,
        limit: u64,
        b: &'a mut p::WorkBudget,
        failure: Option<p::PlanarError>,
    }
    impl std::io::Write for Count<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.bytes = self
                .bytes
                .checked_add(data.len() as u64)
                .filter(|v| *v <= self.limit)
                .ok_or_else(|| {
                    std::io::Error::other("Combined plate document exceeds caller byte limit")
                })?;
            if let Err(e) = self.b.charge(0, data.len() as u64) {
                self.failure = Some(e);
                return Err(std::io::Error::other("Plate document work budget"));
            }
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count {
        bytes: 0,
        limit,
        b,
        failure: None,
    };
    let result = serde_json::to_writer(&mut count, value);
    count.b.checkpoint().map_err(convert)?;
    if let Some(e) = count.failure {
        return Err(convert(e));
    }
    result.map_err(|e| fail("budget_exceeded", e.to_string()))
}

fn add(
    map: &mut BTreeMap<String, LocalIdentity>,
    instance: &str,
    local: &str,
) -> Result<String, DepositionFailure> {
    let id = plate::scoped(instance, local);
    let value = LocalIdentity {
        instance: instance.into(),
        local: local.into(),
    };
    if map
        .insert(id.clone(), value.clone())
        .is_some_and(|old| old != value)
    {
        return Err(fail("plate_identity", "Scoped identity collision"));
    }
    Ok(id)
}
fn local<'a>(
    map: &'a BTreeMap<String, LocalIdentity>,
    instance: &str,
    id: &str,
) -> Result<&'a str, DepositionFailure> {
    let pair = map
        .get(id)
        .ok_or_else(|| fail("plate_identity", "Missing explicit reverse identity"))?;
    if pair.instance != instance || plate::scoped(&pair.instance, &pair.local) != id {
        return Err(fail(
            "plate_identity",
            "Identity belongs to a different source instance",
        ));
    }
    Ok(&pair.local)
}
fn map_feature(
    feature: &mut FeatureSelector,
    instance: &str,
    forward: bool,
    ids: &PlateBindings,
) -> Result<(), DepositionFailure> {
    let f = |name: &str| {
        if forward {
            Ok(plate::scoped(instance, name))
        } else {
            local(&ids.features, instance, name).map(str::to_string)
        }
    };
    let o = |name: &str| {
        if forward {
            Ok(plate::scoped(instance, name))
        } else {
            local(&ids.objects, instance, name).map(str::to_string)
        }
    };
    feature.id = f(&feature.id)?;
    feature.object_id = o(&feature.object_id)?;
    match &mut feature.rule {
        CoverageRule::SacrificialContact {
            model_object_id,
            model_feature_id,
            ..
        } => {
            *model_object_id = o(model_object_id)?;
            *model_feature_id = f(model_feature_id)?;
        }
        CoverageRule::SacrificialContacts { associations, .. } => {
            for association in associations {
                association.model_object_id = o(&association.model_object_id)?;
                association.model_feature_id = f(&association.model_feature_id)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn map_path(
    path: &mut NativePath,
    instance: &str,
    forward: bool,
    ids: &PlateBindings,
) -> Result<(), DepositionFailure> {
    path.id = if forward {
        plate::scoped(instance, &path.id)
    } else {
        local(&ids.paths, instance, &path.id)?.into()
    };
    path.object_id = if forward {
        plate::scoped(instance, &path.object_id)
    } else {
        local(&ids.objects, instance, &path.object_id)?.into()
    };
    for group in &mut path.memberships {
        for m in group {
            m.feature_id = if forward {
                plate::scoped(instance, &m.feature_id)
            } else {
                local(&ids.features, instance, &m.feature_id)?.into()
            };
        }
    }
    Ok(())
}
impl PlateBindings {
    /// The same forward mapping as merge, applied to the actual producer path.
    /// Callers hold a temporary arena for the mapped clone and its hash.
    pub(crate) fn scope_generated_path(
        &self,
        instance: &str,
        path: &NativePath,
        b: &mut p::WorkBudget,
    ) -> Result<NativePath, DepositionFailure> {
        b.metadata(path).map_err(convert)?;
        let count = path.memberships.iter().try_fold(2u64, |n, group| {
            n.checked_add(group.len() as u64)
                .ok_or_else(|| fail("resource_budget", "Path identity count overflow"))
        })?;
        let growth = (instance.len() as u64)
            .checked_add(22)
            .and_then(|n| n.checked_mul(count))
            .and_then(|n| n.checked_mul(16))
            .ok_or_else(|| fail("resource_budget", "Path identity allocation overflow"))?;
        b.charge(growth, count).map_err(convert)?;
        let mut scoped = path.clone();
        map_path(&mut scoped, instance, true, self)?;
        // Forward spelling is not authority: the explicit inverse map must
        // name this generated local path, object and every membership.
        if local(&self.paths, instance, &scoped.id)? != path.id
            || local(&self.objects, instance, &scoped.object_id)? != path.object_id
        {
            return Err(fail(
                "plate_identity",
                "Generated path has different source ownership",
            ));
        }
        for (old, new) in path
            .memberships
            .iter()
            .flatten()
            .zip(scoped.memberships.iter().flatten())
        {
            if local(&self.features, instance, &new.feature_id)? != old.feature_id {
                return Err(fail(
                    "plate_identity",
                    "Generated membership has different source ownership",
                ));
            }
        }
        Ok(scoped)
    }
}
impl DepositionPlan {
    pub fn from_plate(
        plate: plate::FrozenPlate,
        intents: BTreeMap<String, Self>,
        limits: &Limits,
        b: &mut p::WorkBudget,
    ) -> Result<Self, DepositionFailure> {
        super::limits(limits)?;
        let allowance = plate
            .request()
            .resources
            .max_input_bytes
            .min(limits.max_input_bytes);
        let mut original = None;
        let result = manufacturing_request::validation_reads::with_budget(allowance, b, |b| {
            crate::native_plate::verify_plate(&plate, b)
                .map_err(|e| p::error(&e.code, e.message))?;
            b.temporary(|b| {
                let merged = merge(plate, intents, limits, b).map_err(|e| {
                    original = Some(e);
                    p::error("plate_intent", "Local source validation failed")
                })?;
                let retained = crate::native_placement::retained(&merged, b)?;
                b.charge(retained, 0)?;
                Ok((merged, retained))
            })
        });
        result.map_err(|e| {
            if matches!(e.code.as_str(), "resource_budget" | "cancelled") {
                convert(e)
            } else {
                original.unwrap_or_else(|| convert(e))
            }
        })
    }
}
fn merge(
    plate: plate::FrozenPlate,
    mut intents: BTreeMap<String, DepositionPlan>,
    limits: &Limits,
    b: &mut p::WorkBudget,
) -> Result<DepositionPlan, DepositionFailure> {
    plate.ordinary_scope().map_err(convert)?;
    if intents.len() != plate.request().instances.len() {
        return Err(fail(
            "plate_instances",
            "Every complete instance must have exactly one intent",
        ));
    }
    b.metadata(&(&plate, &intents)).map_err(convert)?;
    // Admit the combined inventory and encoding growth BEFORE map allocation.
    // Each occurrence adds a prefix; each reverse row stores the pair and key.
    let mut spans = 0usize;
    let mut memberships = 0usize;
    let mut events = 0usize;
    let mut feature_count = 0usize;
    let mut dependency_count = 0usize;
    for (instance, intent) in &intents {
        let add_count =
            |total: &mut usize, n: usize, limit: usize| -> Result<(), DepositionFailure> {
                *total = total
                    .checked_add(n)
                    .filter(|v| *v <= limit)
                    .ok_or_else(|| {
                        fail(
                            "budget_exceeded",
                            "Combined plate inventory exceeds caller limits",
                        )
                    })?;
                Ok(())
            };
        add_count(&mut events, intent.paths.len(), limits.max_events)?;
        add_count(
            &mut feature_count,
            intent.features.features.len(),
            limits.max_features,
        )?;
        add_count(
            &mut dependency_count,
            intent.dependencies.len(),
            limits.max_memberships,
        )?;
        let mut occurrences = 0u64;
        let mut grow = |n: usize| -> Result<(), DepositionFailure> {
            occurrences = occurrences
                .checked_add(n as u64)
                .ok_or_else(|| fail("resource_budget", "Plate ID count overflow"))?;
            Ok(())
        };
        grow(
            intent
                .objects
                .len()
                .checked_mul(8)
                .ok_or_else(|| fail("resource_budget", "Plate ID count overflow"))?,
        )?;
        grow(
            intent
                .features
                .features
                .len()
                .checked_mul(8)
                .ok_or_else(|| fail("resource_budget", "Plate ID count overflow"))?,
        )?;
        grow(
            intent
                .dependencies
                .len()
                .checked_mul(2)
                .ok_or_else(|| fail("resource_budget", "Plate ID count overflow"))?,
        )?;
        if let Some(p) = &intent.purposes {
            grow(p.recipes.len())?;
        }
        for path in intent.paths.values() {
            add_count(
                &mut spans,
                path.points.len().saturating_sub(1),
                limits.max_spans,
            )?;
            grow(8)?;
            for group in &path.memberships {
                add_count(&mut memberships, group.len(), limits.max_memberships)?;
                grow(group.len())?;
            }
        }
        // Decimal usize prefix needs at most 20 bytes on supported hosts;
        // slash/colon plus instance bytes. 16 is the existing metadata bound.
        let bytes = (instance.len() as u64)
            .checked_add(22)
            .and_then(|n| n.checked_mul(occurrences))
            .and_then(|n| n.checked_mul(16))
            .ok_or_else(|| fail("resource_budget", "Plate ID allocation overflow"))?;
        b.charge(bytes, occurrences).map_err(convert)?;
    }
    let mut ids = PlateBindings {
        objects: BTreeMap::new(),
        features: BTreeMap::new(),
        source_instances: BTreeMap::new(),
        paths: BTreeMap::new(),
    };
    let mut objects = Vec::new();
    let mut features = FeatureSet::default();
    let mut paths = BTreeMap::new();
    let mut deps = Vec::new();
    let mut recipes = Vec::new();
    let mut purposes = BTreeMap::new();
    for instance in &plate.request().instances {
        let intent = intents
            .remove(&instance.id)
            .ok_or_else(|| fail("plate_instances", "Missing declared instance intent"))?;
        if intent.manufacturing.single()? != plate.placed(&instance.id).map_err(convert)? {
            return Err(fail(
                "plate_source",
                "Intent changed its exact placed source",
            ));
        }
        if intent.auxiliary.is_some()
            || intent
                .paths
                .values()
                .any(|v| v.role != ExtrusionRole::Model)
        {
            return Err(fail(
                "unsupported_plate_scope",
                format!(
                    "Instance {} needs bridge/contact/auxiliary replay",
                    instance.id
                ),
            ));
        }
        // This owned local is consumed immediately below. Validate its exact
        // immutable contents once, with the stronger whole-source obligation.
        // Scoping changes only identities/hashes; the final plate comparison
        // also checks every supplied global field and reverse-map row.
        intent.validate_complete_with_budget(limits, b)?;
        let purpose = intent.purposes.ok_or_else(|| {
            fail(
                "plate_purpose",
                "Whole generated plate intent requires source-replayed purpose",
            )
        })?;
        if purpose.paths.len() != intent.paths.len() {
            return Err(fail(
                "plate_purpose",
                "Every plate path must retain actual source generation",
            ));
        }
        for mut o in intent.objects {
            o.id = add(&mut ids.objects, &instance.id, &o.id)?;
            o.instance_id = add(&mut ids.source_instances, &instance.id, &o.instance_id)?;
            objects.push(o);
        }
        for mut f in intent.features.features {
            add(&mut ids.features, &instance.id, &f.id)?;
            map_feature(&mut f, &instance.id, true, &ids)?;
            features.features.push(f);
        }
        for (_, mut path) in intent.paths {
            let mut attribution = purpose
                .paths
                .get(&path.id)
                .ok_or_else(|| fail("plate_purpose", "Missing actual path purpose"))?
                .clone();
            add(&mut ids.paths, &instance.id, &path.id)?;
            map_path(&mut path, &instance.id, true, &ids)?;
            attribution.path_sha256 =
                manufacturing_request::canonical_hash_bounded(&path, b).map_err(convert)?;
            purposes.insert(path.id.clone(), attribution);
            paths.insert(path.id.clone(), path);
        }
        for mut edge in intent.dependencies {
            edge.before = plate::scoped(&instance.id, &edge.before);
            edge.after = plate::scoped(&instance.id, &edge.after);
            deps.push(edge);
        }
        for mut recipe in purpose.recipes {
            recipe.object_id = plate::scoped(&instance.id, &recipe.object_id);
            recipes.push(recipe);
        }
    }
    objects.sort_by(|a, z| a.id.cmp(&z.id));
    features.features.sort_by(|a, z| a.id.cmp(&z.id));
    deps.sort_by(|a, z| (&a.before, &a.after, &a.reason).cmp(&(&z.before, &z.after, &z.reason)));
    if paths.len() > limits.max_events
        || objects.len() > limits.max_events
        || features.features.len() > limits.max_features
        || deps.len() > limits.max_memberships
    {
        return Err(fail(
            "budget_exceeded",
            "Combined plate intent exceeds caller limits",
        ));
    }
    let manufacturing = NativeManufacturingSource::Plate(plate);
    let binding = NativePurposeBinding {
        implementation_sha256: implementation(),
        frozen_plan_sha256: manufacturing_request::canonical_hash_bounded(&manufacturing, b)
            .map_err(convert)?,
        recipes,
        paths: purposes,
    };
    let mut result = DepositionPlan {
        schema: "3dp/deposition-plan/1".into(),
        sha256: String::new(),
        manufacturing_request_sha256: manufacturing.request_sha256().into(),
        manufacturing,
        objects,
        features,
        paths,
        dependencies: deps,
        auxiliary: None,
        purposes: Some(binding),
        plate_bindings: Some(ids),
    };
    result.sha256 = result.bounded_content_hash(b)?;
    document_limit(&result, limits.max_document_bytes, b)?;
    Ok(result)
}
pub(super) fn verify(
    plan: &DepositionPlan,
    plate: &plate::FrozenPlate,
    l: &Limits,
    b: &mut p::WorkBudget,
) -> Result<(), DepositionFailure> {
    crate::native_plate::verify_plate(plate, b).map_err(|e| fail(&e.code, e.message))?;
    if plan.auxiliary.is_some() {
        return Err(fail(
            "unsupported_plate_scope",
            "Plate auxiliary admission needs scoped source replay",
        ));
    }
    let ids = plan
        .plate_bindings
        .as_ref()
        .ok_or_else(|| fail("plate_identity", "Missing explicit source ownership maps"))?;
    let proof = plan
        .purposes
        .as_ref()
        .ok_or_else(|| fail("plate_purpose", "Missing source-replayed purpose"))?;
    if proof.frozen_plan_sha256
        != manufacturing_request::canonical_hash_bounded(&plan.manufacturing, b).map_err(convert)?
    {
        return Err(fail(
            "plate_binding",
            "Plate purposes bind a different frozen source catalog",
        ));
    }
    b.metadata(plan).map_err(convert)?;
    let mut locals = BTreeMap::new();
    for instance in &plate.request().instances {
        b.charge(
            0,
            (ids.paths.len() as u64)
                .saturating_add(plan.dependencies.len() as u64)
                .saturating_add(proof.recipes.len() as u64)
                .saturating_add(plan.objects.len() as u64)
                .saturating_add(plan.features.features.len() as u64),
        )
        .map_err(convert)?;
        // These are untrusted inverse-mapped declarations, not validated
        // constructor results. merge performs the full FS01/structure/complete
        // generation validation once before it consumes any local member.
        let mut paths = BTreeMap::new();
        let mut attributions = BTreeMap::new();
        for (global, pair) in &ids.paths {
            if pair.instance != instance.id {
                continue;
            }
            let mut path = plan
                .paths
                .get(global)
                .ok_or_else(|| fail("plate_identity", "Missing declared scoped path"))?
                .clone();
            map_path(&mut path, &instance.id, false, ids)?;
            let mut attribution = proof
                .paths
                .get(global)
                .ok_or_else(|| fail("plate_purpose", "Missing declared scoped path purpose"))?
                .clone();
            // Only the ID frame changes. Purpose, generation and result hashes
            // remain supplied claims until strict local replay compares them.
            // The original global path hash is checked by the final exact
            // remerge comparison, after forward scoping restores that frame.
            attribution.path_sha256 =
                manufacturing_request::canonical_hash_bounded(&path, b).map_err(convert)?;
            attributions.insert(path.id.clone(), attribution);
            paths.insert(path.id.clone(), path);
        }
        let mut deps = Vec::new();
        for edge in &plan.dependencies {
            let pair = ids
                .paths
                .get(&edge.before)
                .ok_or_else(|| fail("plate_identity", "Missing dependency owner"))?;
            if pair.instance != instance.id {
                continue;
            }
            deps.push(Dependency {
                before: local(&ids.paths, &instance.id, &edge.before)?.into(),
                after: local(&ids.paths, &instance.id, &edge.after)?.into(),
                reason: edge.reason.clone(),
            });
        }
        let mut recipes = Vec::new();
        for recipe in &proof.recipes {
            let pair = ids
                .objects
                .get(&recipe.object_id)
                .ok_or_else(|| fail("plate_identity", "Missing generator owner"))?;
            if pair.instance != instance.id {
                continue;
            }
            let mut recipe = recipe.clone();
            recipe.object_id = local(&ids.objects, &instance.id, &recipe.object_id)?.into();
            recipes.push(recipe);
        }
        let mut objects = Vec::new();
        for object in &plan.objects {
            let pair = ids
                .objects
                .get(&object.id)
                .ok_or_else(|| fail("plate_identity", "Missing object owner"))?;
            if pair.instance != instance.id {
                continue;
            }
            let mut object = object.clone();
            object.id = local(&ids.objects, &instance.id, &object.id)?.into();
            object.instance_id =
                local(&ids.source_instances, &instance.id, &object.instance_id)?.into();
            objects.push(object);
        }
        let mut features = FeatureSet::default();
        for feature in &plan.features.features {
            let pair = ids
                .features
                .get(&feature.id)
                .ok_or_else(|| fail("plate_identity", "Missing feature owner"))?;
            if pair.instance != instance.id {
                continue;
            }
            let mut feature = feature.clone();
            map_feature(&mut feature, &instance.id, false, ids)?;
            features.features.push(feature);
        }
        // Inventory clones are covered by metadata(plan) above. Reserve this
        // separate placed-source clone before allocating it; all reconstructed
        // locals and the expected merged plan die in validate_scope's arena.
        let placed = plate.placed(&instance.id).map_err(convert)?;
        b.metadata(placed).map_err(convert)?;
        let manufacturing = NativeManufacturingSource::Single(placed.clone());
        let binding = NativePurposeBinding {
            implementation_sha256: proof.implementation_sha256.clone(),
            frozen_plan_sha256: manufacturing_request::canonical_hash_bounded(&manufacturing, b)
                .map_err(convert)?,
            recipes,
            paths: attributions,
        };
        let mut local = DepositionPlan {
            schema: "3dp/deposition-plan/1".into(),
            sha256: String::new(),
            manufacturing_request_sha256: manufacturing.request_sha256().into(),
            manufacturing,
            objects,
            features,
            paths,
            dependencies: deps,
            auxiliary: None,
            purposes: Some(binding),
            plate_bindings: None,
        };
        local.sha256 = local.bounded_content_hash(b)?;
        locals.insert(instance.id.clone(), local);
    }
    let expected = merge(plate.clone(), locals, l, b)?;
    if expected != *plan {
        return Err(fail(
            "plate_replay",
            "Combined paths, boundaries, identity or purposes differ from original source replay",
        ));
    }
    Ok(())
}
