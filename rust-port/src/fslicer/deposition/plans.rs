use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedCommandPlan {
    pub schema: String,
    pub sha256: String,
    pub implementation_sha256: String,
    pub source_sha256: String,
    /// Original commands/annotations survive round trip, including ignored headers.
    pub source_text: String,
    pub options: ImportOptions,
    pub events: Vec<Event>,
    pub features: FeatureSet,
    pub coverage: CoverageReport,
}
impl ObservedCommandPlan {
    pub(super) fn from_text(
        source_text: String,
        options: ImportOptions,
    ) -> Result<Self, DepositionFailure> {
        let events = import::parse(&source_text, &options)?;
        let mut plan = Self {
            schema: "3dp/observed-command-plan/1".into(),
            sha256: String::new(),
            implementation_sha256: implementation(),
            source_sha256: evidence::digest_bytes(source_text.as_bytes()),
            source_text,
            options,
            events,
            features: FeatureSet::default(),
            coverage: CoverageReport {
                checked_features: 0,
                covered_path_mm: BTreeMap::new(),
                unresolved: Vec::new(),
            },
        };
        plan.sha256 = plan.content_hash()?;
        Ok(plan)
    }
    pub fn objects(&self) -> Vec<ObjectIdentity> {
        self.options
            .object_bindings
            .values()
            .map(|o| (o.id.clone(), o.clone()))
            .collect::<BTreeMap<_, _>>()
            .into_values()
            .collect()
    }
    pub fn content_hash(&self) -> Result<String, DepositionFailure> {
        hash(&(
            &self.schema,
            &self.implementation_sha256,
            &self.source_sha256,
            &self.options,
            &self.events,
            &self.features,
            &self.coverage,
        ))
    }
    pub fn with_features(&self, features: FeatureSet) -> Result<Self, DepositionFailure> {
        self.validate(&self.options.limits)?;
        let mut result = self.clone();
        result.coverage = attribute_events(
            &mut result.events,
            &self.objects(),
            &features,
            &self.options.limits,
        )?;
        result.features = features;
        result.sha256 = result.content_hash()?;
        Ok(result)
    }
    pub fn validate(&self, l: &Limits) -> Result<(), DepositionFailure> {
        super::limits(l)?;
        if self.schema != "3dp/observed-command-plan/1"
            || self.implementation_sha256 != implementation()
        {
            return Err(fail(
                "unsupported_version",
                "Observed plan schema/parser identity differs from this implementation; reimport the preserved source explicitly.",
            ));
        }
        if self.source_text.len() as u64 > l.max_input_bytes
            || self.events.len() > l.max_events
            || self.source_text.lines().count() > l.max_lines
            || self
                .source_text
                .lines()
                .any(|line| line.len() > l.max_line_bytes)
        {
            return Err(fail(
                "budget_exceeded",
                "Observed plan exceeds the caller's input/event/line limits.",
            ));
        }
        if evidence::digest_bytes(self.source_text.as_bytes()) != self.source_sha256
            || self.content_hash()? != self.sha256
        {
            return Err(fail(
                "stale_hash",
                "Observed source or content hash changed.",
            ));
        }
        // Reinterpret the retained bytes: consistently rehashing forged chronology,
        // tool, volume, role or geometry cannot manufacture an accepted observation.
        let mut replay_options = self.options.clone();
        replay_options.limits.max_events = replay_options.limits.max_events.min(l.max_events);
        replay_options.limits.max_spans = replay_options.limits.max_spans.min(l.max_spans);
        let mut expected = import::parse(&self.source_text, &replay_options)?;
        let objects = self.objects();
        let report = attribute_events(&mut expected, &objects, &self.features, l)?;
        validate_feature_mapping(&self.events, &objects, &self.features, l)?;
        if expected != self.events || report != self.coverage {
            return Err(fail(
                "observation_mismatch",
                "Stored events/coverage differ from the exact source's nominal interpretation.",
            ));
        }
        Ok(())
    }
    pub fn read(path: &Path, l: &Limits) -> Result<Self, DepositionFailure> {
        let plan: Self = read_document(path, l)?;
        plan.validate(l)?;
        Ok(plan)
    }
    pub fn publish(&self, path: &Path) -> Result<(), DepositionFailure> {
        self.validate(&self.options.limits)?;
        super::publish(self, path)
    }
}

fn auxiliary_hash(
    value: &impl Serialize,
    b: &mut crate::planar::WorkBudget,
) -> Result<String, DepositionFailure> {
    b.temporary(|b| {
        b.canonical_json_scratch(value)?;
        b.charge(128, 1)?;
        let h = hash(value).map_err(|e| crate::planar::error(&e.code, e.message))?;
        let size = h.capacity() as u64;
        Ok((h, size))
    })
    .map_err(|e| fail(&e.code, e.message))
}

/// A single optional generated first-slab auxiliary batch. The original
/// consumers are reconstructed from all nonauxiliary paths in the containing
/// plan; no recursively embedded plan or caller-declared auxiliary geometry is
/// trusted. Full generation is replayed before separate ownership is admitted.
/// Dependencies are the exact sorted consumer-plus-generated sequence, including
/// multiplicity; additional caller edges require a newly generated admission.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuxiliaryAdmission {
    pub policy: crate::fill::AuxiliaryPolicy,
    pub consumers_sha256: String,
    pub consumer_dependencies: Vec<Dependency>,
    #[serde(default)]
    pub consumer_purposes: Option<NativePurposeBinding>,
    pub generated_result_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DepositionPlan {
    pub schema: String,
    pub sha256: String,
    pub manufacturing_request_sha256: String,
    pub manufacturing: NativeManufacturingSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plate_bindings: Option<PlateBindings>,
    pub objects: Vec<ObjectIdentity>,
    pub features: FeatureSet,
    /// An unordered intent set, encoded by stable path ID.
    pub paths: BTreeMap<String, NativePath>,
    pub dependencies: Vec<Dependency>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auxiliary: Option<AuxiliaryAdmission>,
    /// Optional generator-replayed per-path purpose; absent paths remain unknown.
    #[serde(default)]
    pub purposes: Option<NativePurposeBinding>,
}
impl DepositionPlan {
    pub fn new(
        source: &manufacturing_request::FrozenPlan,
        paths: BTreeMap<String, NativePath>,
        mut dependencies: Vec<Dependency>,
        l: &Limits,
    ) -> Result<Self, DepositionFailure> {
        let (objects, features) = manufacturing_bindings(source, l)?;
        dependencies.sort_by(|a, b| {
            (&a.before, &a.after, &a.reason).cmp(&(&b.before, &b.after, &b.reason))
        });
        let mut result = Self {
            schema: "3dp/deposition-plan/1".into(),
            sha256: String::new(),
            manufacturing_request_sha256: source.request_sha256().into(),
            manufacturing: NativeManufacturingSource::Single(source.clone()),
            plate_bindings: None,
            objects,
            features,
            paths,
            dependencies,
            auxiliary: None,
            purposes: None,
        };
        result.sha256 = result.content_hash()?;
        result.validate(l)?;
        Ok(result)
    }
    /// Construct from the same caller allowance that owns an enclosing native
    /// source sweep. Every source check, including validation after the owned
    /// paths are assembled, retains its original FS01/parser ceiling.
    pub(crate) fn new_with_budget(
        source: &manufacturing_request::FrozenPlan,
        paths: BTreeMap<String, NativePath>,
        mut dependencies: Vec<Dependency>,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
    ) -> Result<Self, DepositionFailure> {
        let (objects, features) =
            manufacturing::manufacturing_bindings_with_budget(source, l, budget)?;
        budget
            .metadata(source)
            .map_err(|e| fail(&e.code, e.message))?;
        dependencies.sort_by(|a, b| {
            (&a.before, &a.after, &a.reason).cmp(&(&b.before, &b.after, &b.reason))
        });
        let mut result = Self {
            schema: "3dp/deposition-plan/1".into(),
            sha256: String::new(),
            manufacturing_request_sha256: source.request_sha256().into(),
            manufacturing: NativeManufacturingSource::Single(source.clone()),
            plate_bindings: None,
            objects,
            features,
            paths,
            dependencies,
            auxiliary: None,
            purposes: None,
        };
        result.sha256 = result.bounded_content_hash(budget)?;
        result.validate_with_budget(l, budget)?;
        Ok(result)
    }
    /// Admit exactly a replayed auxiliary batch, retaining original consumer
    /// identity. No supplied geometry/material/source association is authoritative.
    pub fn new_with_auxiliary(
        consumers: &Self,
        generated: &crate::fill::AuxiliaryResult,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
    ) -> Result<Self, DepositionFailure> {
        if consumers.auxiliary.is_some() {
            return Err(fail(
                "auxiliary_recursion",
                "Auxiliary batches cannot recursively consume auxiliary intent.",
            ));
        }
        budget
            .metadata(consumers)
            .map_err(|e| fail(&e.code, e.message))?;
        budget
            .metadata(generated)
            .map_err(|e| fail(&e.code, e.message))?;
        // Full consumer validation happens inside the final source-read-bounded
        // replay below; validating first outside that scope would duplicate and
        // leave document allocations outside this caller's remaining budget.
        let mut result = consumers.clone();
        result.auxiliary = Some(AuxiliaryAdmission {
            policy: generated.policy.clone(),
            consumers_sha256: consumers.sha256.clone(),
            consumer_dependencies: consumers.dependencies.clone(),
            consumer_purposes: consumers.purposes.clone(),
            generated_result_sha256: auxiliary_hash(generated, budget)?,
        });
        if consumers
            .paths
            .len()
            .checked_add(generated.paths.len())
            .is_none_or(|n| n > l.max_events)
            || consumers
                .dependencies
                .len()
                .checked_add(generated.dependencies.len())
                .is_none_or(|n| n > l.max_memberships)
        {
            return Err(fail(
                "budget_exceeded",
                "Merged auxiliary path/dependency limit exceeded.",
            ));
        }
        for object in &generated.objects {
            if result
                .objects
                .iter()
                .any(|o| o.id == object.object.id || o.instance_id == object.object.instance_id)
            {
                return Err(fail(
                    "auxiliary_identity",
                    "Auxiliary object aliases an existing source identity.",
                ));
            }
            result.objects.push(object.object.clone());
        }
        result.objects.sort_by(|a, b| a.id.cmp(&b.id));
        for path in &generated.paths {
            if result.paths.insert(path.id.clone(), path.clone()).is_some() {
                return Err(fail(
                    "auxiliary_identity",
                    "Auxiliary path aliases a consumer path.",
                ));
            }
        }
        result
            .dependencies
            .extend(generated.dependencies.iter().cloned());
        result.dependencies.sort_by(|a, b| {
            (&a.before, &a.after, &a.reason).cmp(&(&b.before, &b.after, &b.reason))
        });
        result.sha256 = result.bounded_content_hash(budget)?;
        result.validate_with_budget(l, budget)?;
        Ok(result)
    }

    fn replay_auxiliary(
        &self,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
        expected_objects: &mut Vec<ObjectIdentity>,
    ) -> Result<BTreeMap<String, String>, DepositionFailure> {
        let Some(binding) = &self.auxiliary else {
            return Ok(BTreeMap::new());
        };
        if self.paths.len() > l.max_events
            || self.objects.len() > l.max_events
            || self.dependencies.len() > l.max_memberships
            || binding.consumer_dependencies.len() > l.max_memberships
            || binding.policy.source_object_ids.len() > l.max_events
        {
            return Err(fail(
                "budget_exceeded",
                "Auxiliary admission exceeds native limits.",
            ));
        }
        budget
            .metadata(self)
            .map_err(|e| fail(&e.code, e.message))?;
        // Source IDs, not the untrusted object-role vector, identify consumers.
        budget
            .charge(
                expected_objects.len() as u64 * 128,
                self.paths.len() as u64 * (expected_objects.len().max(1).ilog2() as u64 + 1),
            )
            .map_err(|e| fail(&e.code, e.message))?;
        let source_ids: BTreeSet<_> = expected_objects.iter().map(|o| o.id.as_str()).collect();
        let paths = self
            .paths
            .iter()
            .filter(|(_, p)| source_ids.contains(p.object_id.as_str()))
            .map(|(id, p)| (id.clone(), p.clone()))
            .collect();
        let mut consumers = Self {
            schema: self.schema.clone(),
            sha256: String::new(),
            manufacturing_request_sha256: self.manufacturing_request_sha256.clone(),
            manufacturing: self.manufacturing.clone(),
            plate_bindings: None,
            objects: expected_objects.clone(),
            features: self.features.clone(),
            paths,
            dependencies: binding.consumer_dependencies.clone(),
            auxiliary: None,
            purposes: binding.consumer_purposes.clone(),
        };
        consumers.sha256 = consumers.bounded_content_hash(budget)?;
        if consumers.sha256 != binding.consumers_sha256 {
            return Err(fail(
                "auxiliary_consumers_changed",
                "Auxiliary proof does not bind these exact nonauxiliary consumers.",
            ));
        }
        // Source bindings were independently verified in this validation's
        // completed parser stage. Check all reconstructed native consumer paths
        // and dependencies against them before entering geometry-only replay.
        consumers.validate_bound(l, budget, expected_objects.clone(), self.features.clone())?;
        if let Some(proof) = &consumers.purposes {
            // The reconstructed consumer intent carries the producers'
            // declared purposes; check them structurally against it.
            if purpose::has_bridge_recipes(&proof.recipes) {
                return Err(fail(
                    "unsupported_auxiliary_scope",
                    "Bridge-backed auxiliary consumer is outside the auxiliary route",
                ));
            }
            purpose::verify_structure(&consumers, proof, l, budget, false)?;
        }
        // No caller result, object row, path label or consistently recomputed hash
        // can substitute for this source/section/clearance/volume replay.
        let regenerated = crate::fill::generate_auxiliary_verified(
            self.manufacturing.single()?,
            &consumers,
            &binding.policy,
            l,
            budget,
        )
        .map_err(|e| fail(&e.code, e.message))?;
        if auxiliary_hash(&regenerated, budget)? != binding.generated_result_sha256 {
            return Err(fail(
                "auxiliary_generation_changed",
                "Auxiliary generation result differs from independently replayed source and consumers.",
            ));
        }
        if self.paths.len() != consumers.paths.len() + regenerated.paths.len() {
            return Err(fail(
                "auxiliary_paths_changed",
                "Missing or extra auxiliary paths.",
            ));
        }
        for path in &regenerated.paths {
            if self.paths.get(&path.id) != Some(path) || path.role != ExtrusionRole::Auxiliary {
                return Err(fail(
                    "auxiliary_paths_changed",
                    "Actual auxiliary path/role/bead/volume differs from generation.",
                ));
            }
        }
        budget
            .charge(
                (self.dependencies.len()
                    + consumers.dependencies.len()
                    + regenerated.dependencies.len()) as u64
                    * 128,
                (self.dependencies.len()
                    + consumers.dependencies.len()
                    + regenerated.dependencies.len()) as u64
                    * (self.dependencies.len().max(1).ilog2() as u64 + 1),
            )
            .map_err(|e| fail(&e.code, e.message))?;
        let mut expected_edges: Vec<_> = consumers
            .dependencies
            .iter()
            .chain(&regenerated.dependencies)
            .collect();
        expected_edges.sort_by(|a, b| {
            (&a.before, &a.after, &a.reason).cmp(&(&b.before, &b.after, &b.reason))
        });
        if self.dependencies.iter().ne(expected_edges.into_iter()) {
            return Err(fail(
                "auxiliary_dependencies_changed",
                "Dependencies differ from the exact sorted consumer and generated union, including multiplicity.",
            ));
        }
        let mut materials = BTreeMap::new();
        for aux in regenerated.objects {
            budget
                .charge(
                    512 + (aux.object.id.len()
                        + aux.object.instance_id.len()
                        + aux.material_id.len()) as u64,
                    expected_objects.len() as u64
                        + consumers.objects.len() as u64 * aux.source_object_ids.len() as u64,
                )
                .map_err(|e| fail(&e.code, e.message))?;
            if aux.object.role != ObjectRole::Auxiliary
                || expected_objects
                    .iter()
                    .any(|o| o.id == aux.object.id || o.instance_id == aux.object.instance_id)
                || aux.source_object_ids.is_empty()
                || aux
                    .source_object_ids
                    .iter()
                    .any(|id| !consumers.objects.iter().any(|o| &o.id == id))
            {
                return Err(fail(
                    "auxiliary_identity",
                    "Generated auxiliary must have separate ownership and actual source objects.",
                ));
            }
            materials.insert(aux.object.id.clone(), aux.material_id);
            expected_objects.push(aux.object);
        }
        Ok(materials)
    }
    pub fn content_hash(&self) -> Result<String, DepositionFailure> {
        let original = hash(&(
            &self.schema,
            &self.manufacturing_request_sha256,
            &self.manufacturing,
            &self.objects,
            &self.features,
            &self.paths,
            &self.dependencies,
            &self.auxiliary,
            &self.purposes,
        ))?;
        match &self.plate_bindings {
            None => Ok(original),
            Some(binding) => hash(&(original, binding)),
        }
    }
    pub(super) fn bounded_content_hash(
        &self,
        b: &mut crate::planar::WorkBudget,
    ) -> Result<String, DepositionFailure> {
        b.temporary(|b| {
            // Named struct JSON is at least as large as the canonical content
            // tuple and bounds the same fields' temporary Value trees.
            b.canonical_json_scratch(self)?;
            b.charge(128, 1)?;
            let h = self
                .content_hash()
                .map_err(|e| crate::planar::error(&e.code, e.message))?;
            let bytes = h.capacity() as u64;
            Ok((h, bytes))
        })
        .map_err(|e| fail(&e.code, e.message))
    }
    /// Use the source resource contract for standalone reopen. Callers already
    /// holding a work budget use validate_with_budget so auxiliary replay shares
    /// the remaining input/work/deadline instead of minting per-object budgets.
    pub fn validate(&self, l: &Limits) -> Result<(), DepositionFailure> {
        let mut budget = crate::planar::WorkBudget::new(&self.manufacturing.resources())
            .map_err(|e| fail(&e.code, e.message))?;
        self.validate_with_budget(l, &mut budget)
    }
    pub fn validate_with_budget(
        &self,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
    ) -> Result<(), DepositionFailure> {
        self.validate_scope(l, budget, false)
    }

    /// Plate membership additionally requires that every path of the intent
    /// carries its producer's purpose (a whole-source generation), checked
    /// structurally against the attached binding.
    pub(super) fn validate_complete_with_budget(
        &self,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
    ) -> Result<(), DepositionFailure> {
        self.manufacturing.single()?;
        self.validate_scope(l, budget, true)
    }

    /// FS01 source binding plus the structural checks of paths, dependencies
    /// and the attached purpose binding. Walls and fills are not regenerated.
    fn validate_scope(
        &self,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
        complete: bool,
    ) -> Result<(), DepositionFailure> {
        // Validation retains no copies or regenerated polygons. All input/work
        // charges remain consumed; only genuinely dead allocation scratch drops.
        let mut original_failure = None;
        let source_limit = self.manufacturing.resources().max_input_bytes;
        let source_limit = match &self.manufacturing {
            NativeManufacturingSource::Plate(_) => source_limit.min(l.max_input_bytes),
            NativeManufacturingSource::Single(_) => source_limit,
        };
        let outcome =
            manufacturing_request::validation_reads::with_budget(source_limit, budget, |budget| {
                budget.temporary(|budget| {
                    // Native events, binding copies and dependency maps outlive only
                    // this validation. Hash trees and source parsers have shorter scopes.
                    budget.metadata(self)?;
                    let span_count = self
                        .paths
                        .values()
                        .try_fold(0_u64, |n, path| n.checked_add(path.points.len() as u64))
                        .ok_or_else(|| {
                            crate::planar::error("resource_budget", "Native span count overflow")
                        })?;
                    budget.charge(
                        0,
                        span_count
                            .checked_mul(self.features.features.len() as u64 + 1)
                            .ok_or_else(|| {
                                crate::planar::error(
                                    "resource_budget",
                                    "Source validation work overflow",
                                )
                            })?,
                    )?;
                    let validation = self.validate_inner(l, budget, complete);
                    if let Err(error) = validation {
                        // Preserve the original exit/hint and primary error by move.
                        // The placeholder only exits the allocation scope; it is never
                        // returned instead of the actual validation failure.
                        original_failure = Some(error);
                        return Err(crate::planar::error(
                            "native_validation",
                            "Native validation failed",
                        ));
                    }
                    Ok(((), 0))
                })
            });
        match outcome {
            Ok(()) => Ok(()),
            Err(error) if matches!(error.code.as_str(), "resource_budget" | "cancelled") => {
                Err(fail(&error.code, error.message))
            }
            Err(error) => Err(original_failure.unwrap_or_else(|| fail(&error.code, error.message))),
        }
    }
    fn validate_inner(
        &self,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
        complete: bool,
    ) -> Result<(), DepositionFailure> {
        budget.checkpoint().map_err(|e| fail(&e.code, e.message))?;
        super::limits(l)?;
        if self.schema != "3dp/deposition-plan/1" || !is_hash(&self.manufacturing_request_sha256) {
            return Err(fail(
                "invalid_identity",
                "Native intent requires the immutable manufacturing request hash.",
            ));
        }
        if self.sha256 != self.bounded_content_hash(budget)? {
            return Err(fail("stale_hash", "Native intent content hash changed."));
        }
        budget.checkpoint().map_err(|e| fail(&e.code, e.message))?;
        if let NativeManufacturingSource::Plate(plate) = &self.manufacturing {
            return super::plate::verify(self, plate, l, budget);
        }
        if self.plate_bindings.is_some() {
            return Err(fail(
                "plate_identity",
                "Single source cannot carry plate ownership",
            ));
        }
        let (objects, features) = manufacturing::manufacturing_bindings_with_budget(
            self.manufacturing.single()?,
            l,
            budget,
        )?;
        // Check source-bound selectors BEFORE any generation consumes them.
        if self.manufacturing_request_sha256 != self.manufacturing.request_sha256()
            || self.features != features
        {
            return Err(fail(
                "source_binding_mismatch",
                "Native selectors differ from independently verified FS01 bindings.",
            ));
        }
        let mut original_failure = None;
        let result = manufacturing_request::validation_reads::without_source_reads(|| {
            match self.validate_bound(l, budget, objects, features) {
                Ok(()) => Ok(()),
                Err(e) => {
                    original_failure = Some(e);
                    Err(crate::planar::error(
                        "native_validation",
                        "Native replay failed",
                    ))
                }
            }
        });
        result.map_err(|e| {
            if matches!(e.code.as_str(), "resource_budget" | "cancelled") {
                fail(&e.code, e.message)
            } else {
                original_failure.unwrap_or_else(|| fail(&e.code, e.message))
            }
        })?;
        if let Some(binding) = &self.purposes {
            purpose::verify_structure(self, binding, l, budget, complete)?;
        } else if complete {
            return Err(fail("plate_purpose", "Missing complete source generation"));
        }
        Ok(())
    }

    /// The caller has verified FS01 once and holds a zero-document-read guard.
    /// Native validation and auxiliary replay cannot allocate another parser.
    fn validate_bound(
        &self,
        l: &Limits,
        budget: &mut crate::planar::WorkBudget,
        mut objects: Vec<ObjectIdentity>,
        features: FeatureSet,
    ) -> Result<(), DepositionFailure> {
        let admitted_materials = self.replay_auxiliary(l, budget, &mut objects)?;
        objects.sort_by(|a, b| a.id.cmp(&b.id));
        if self.manufacturing_request_sha256 != self.manufacturing.request_sha256()
            || self.objects != objects
            || self.features != features
        {
            return Err(fail(
                "source_binding_mismatch",
                "Native object identities, selectors or coverage rules differ from the independently verified FS01 request.",
            ));
        }
        if self.paths.is_empty()
            || self.paths.len() > l.max_events
            || self.dependencies.len() > l.max_memberships
        {
            return Err(fail(
                "budget_exceeded",
                "Native path/dependency set is empty or exceeds limits.",
            ));
        }
        geometry::objects_valid(&self.objects)?;
        let mut spans = 0usize;
        for (key, path) in &self.paths {
            if self
                .manufacturing
                .single()?
                .request()
                .declaration()
                .objects
                .iter()
                .find(|o| o.id == path.object_id)
                .map(|o| &o.material_id)
                .or_else(|| admitted_materials.get(&path.object_id))
                .is_none_or(|material| material != &path.material_id)
            {
                return Err(fail(
                    "material_mismatch",
                    format!("Path {key} changes its FS01 object's material identity."),
                ));
            }
            if key != &path.id
                || key.is_empty()
                || path.material_id.is_empty()
                || !self.objects.iter().any(|o| o.id == path.object_id)
                || path.points.len() < 2
                || path.memberships.len() != path.points.len() - 1
                || !positive(path.stratum.height_mm)
                || !finite(path.stratum.top_z_mm)
                || path.stratum.id.is_empty()
            {
                return Err(fail(
                    "invalid_path",
                    format!(
                        "Path {key} lacks identity, material, stratum, geometry or exact subspan mapping."
                    ),
                ));
            }
            if path
                .points
                .iter()
                .any(|p| !geometry::valid_point(*p) || p.0[2] != path.stratum.top_z_mm)
            {
                return Err(fail(
                    "frame_mismatch",
                    format!(
                        "Path {key} is not finite planar geometry in its declared plate stratum."
                    ),
                ));
            }
            spans = spans
                .checked_add(path.points.len() - 1)
                .ok_or_else(|| fail("budget_exceeded", "Span count overflow."))?;
            if spans > l.max_spans {
                return Err(fail("budget_exceeded", "Native span budget exceeded."));
            }
            if path.role == ExtrusionRole::Unknown {
                return Err(fail(
                    "invalid_role",
                    "Native intent must declare its extrusion role.",
                ));
            }
            let area = bead_area(&path.bead)?;
            if path.role == ExtrusionRole::Bridge
                && matches!(path.bead.cross_section, CrossSection::RoundedRectangle)
            {
                return Err(fail(
                    "invalid_profile",
                    "Bridge intent needs its own declared area; rounded supported-bead area cannot be assumed.",
                ));
            }
            let length: f64 = path
                .points
                .windows(2)
                .map(|p| geometry::distance(p[0], p[1]))
                .sum();
            let target = length * area;
            if !positive(path.desired_volume_mm3)
                || !positive(target)
                || (path.desired_volume_mm3 - target).abs() > 64.0 * f64::EPSILON * target.max(1.0)
            {
                return Err(fail(
                    "volume_mismatch",
                    format!(
                        "Path {key}: desired volume differs from the declared cross-section integral."
                    ),
                ));
            }
        }
        let events: Vec<_> = self
            .paths
            .values()
            .map(native_event)
            .collect::<Result<_, _>>()?;
        validate_feature_mapping(&events, &self.objects, &self.features, l)?;
        // Kahn's algorithm detects actual dependency cycles without recursion.
        let mut degree: BTreeMap<&str, usize> =
            self.paths.keys().map(|k| (k.as_str(), 0)).collect();
        let mut after: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut edges = BTreeSet::new();
        for d in &self.dependencies {
            if d.reason.is_empty()
                || !degree.contains_key(d.before.as_str())
                || !degree.contains_key(d.after.as_str())
                || !edges.insert((&d.before, &d.after))
            {
                return Err(fail(
                    "invalid_dependency",
                    "Dependencies must name distinct existing paths with explicit reasons.",
                ));
            }
            *degree.get_mut(d.after.as_str()).unwrap() += 1;
            after.entry(&d.before).or_default().push(&d.after);
        }
        let mut ready: BTreeSet<&str> = degree
            .iter()
            .filter_map(|(k, n)| (*n == 0).then_some(*k))
            .collect();
        let mut visited = 0;
        while let Some(id) = ready.pop_first() {
            visited += 1;
            for next in after.get(id).into_iter().flatten() {
                let n = degree.get_mut(next).unwrap();
                *n -= 1;
                if *n == 0 {
                    ready.insert(next);
                }
            }
        }
        if visited != self.paths.len() {
            return Err(fail(
                "dependency_cycle",
                "Native deposition dependencies contain a cycle.",
            ));
        }
        Ok(())
    }
    pub fn read(path: &Path, l: &Limits) -> Result<Self, DepositionFailure> {
        let p: Self = read_document(path, l)?;
        p.validate(l)?;
        Ok(p)
    }
    pub fn publish(&self, path: &Path, l: &Limits) -> Result<(), DepositionFailure> {
        self.validate(l)?;
        super::publish(self, path)
    }
}

pub fn bead_area(bead: &DesiredBead) -> Result<f64, DepositionFailure> {
    if !positive(bead.width_mm) || !positive(bead.height_mm) {
        return Err(fail(
            "invalid_profile",
            "Desired bead dimensions must be positive and finite.",
        ));
    }
    let area = match bead.cross_section {
        CrossSection::RoundedRectangle => {
            if bead.width_mm < bead.height_mm {
                return Err(fail(
                    "invalid_profile",
                    "Rounded-rectangle bead requires width >= height.",
                ));
            }
            bead.height_mm * (bead.width_mm - bead.height_mm)
                + std::f64::consts::PI * bead.height_mm.powi(2) / 4.0
        }
        CrossSection::DeclaredArea { area_mm2 } => area_mm2,
    };
    if !positive(area) {
        return Err(fail(
            "invalid_profile",
            "Bead area must be positive and finite.",
        ));
    }
    Ok(area)
}
fn native_event(path: &NativePath) -> Result<Event, DepositionFailure> {
    let area = bead_area(&path.bead)?;
    let annotation = |value_mm, kind, key: &str| DimensionAnnotation {
        value_mm,
        kind,
        source_line: 0,
        source_key: key.into(),
    };
    let spans = path
        .points
        .windows(2)
        .zip(&path.memberships)
        .map(|(p, m)| MotionSpan {
            start: p[0],
            end: p[1],
            volumes: Volumes {
                desired_mm3: Some(geometry::distance(p[0], p[1]) * area),
                ..Volumes::default()
            },
            memberships: m.clone(),
        })
        .collect();
    Ok(Event {
        id: path.id.clone(),
        source_line: None,
        raw_command: None,
        kind: EventKind::Motion,
        timing: Timing::Motion { duration_s: None },
        tool: Some(path.tool),
        object_id: Some(path.object_id.clone()),
        donor_object: None,
        donor_role: None,
        extrusion_role: path.role.clone(),
        layer: 0,
        stratum: Some(path.stratum.clone()),
        material_id: Some(path.material_id.clone()),
        profile: LocalProfile {
            width: Some(annotation(
                path.bead.width_mm,
                DimensionKind::DesiredWidth,
                "native_desired_width",
            )),
            extrusion_height: Some(annotation(
                path.bead.height_mm,
                DimensionKind::DesiredExtrusionHeight,
                "native_desired_height",
            )),
            stratum_height: Some(annotation(
                path.stratum.height_mm,
                DimensionKind::PlannedStratumHeight,
                "native_stratum_height",
            )),
        },
        feed_mm_s: None,
        volumes: Volumes {
            desired_mm3: Some(path.desired_volume_mm3),
            ..Volumes::default()
        },
        spans,
        geometry_status: GeometryStatus::Known,
        execution_uncertain: false,
        diagnostics: Vec::new(),
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleSource {
    Native {
        intent: Box<DepositionPlan>,
    },
    Observed {
        observation: Box<ObservedCommandPlan>,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduledPlan {
    pub schema: String,
    pub sha256: String,
    pub source: ScheduleSource,
    /// Native path ordering is a precursor to FS07 travel/process planning.
    /// Imported chronology is an attributed hybrid, never editable design intent.
    pub scope: String,
    pub events: Vec<Event>,
}
impl ScheduledPlan {
    pub fn from_observed(
        observation: &ObservedCommandPlan,
        l: &Limits,
    ) -> Result<Self, DepositionFailure> {
        observation.validate(l)?;
        let mut result=Self {schema:"3dp/scheduled-plan/1".into(),sha256:String::new(),
            source:ScheduleSource::Observed {observation:Box::new(observation.clone())},
            scope:"observed_command_chronology; opaque barriers unresolved; no recovered design intent".into(),
            events:observation.events.clone()};
        result.sha256 = result.content_hash()?;
        Ok(result)
    }
    pub fn from_native(
        intent: &DepositionPlan,
        order: &[String],
        l: &Limits,
    ) -> Result<Self, DepositionFailure> {
        intent.validate(l)?;
        let events = order
            .iter()
            .map(|id| {
                intent
                    .paths
                    .get(id)
                    .ok_or_else(|| fail("invalid_schedule", "Order references an unknown path."))
                    .and_then(native_event)
            })
            .collect::<Result<_, _>>()?;
        let mut result=Self {schema:"3dp/scheduled-plan/1".into(),sha256:String::new(),
            source:ScheduleSource::Native {intent:Box::new(intent.clone())},
            scope:"native_deposition_order_only; FS07 must add checked travel and process actions before lowering".into(),events};
        result.sha256 = result.content_hash()?;
        result.validate(l)?;
        Ok(result)
    }
    pub fn content_hash(&self) -> Result<String, DepositionFailure> {
        hash(&(&self.schema, &self.source, &self.scope, &self.events))
    }
    pub fn validate(&self, l: &Limits) -> Result<(), DepositionFailure> {
        super::limits(l)?;
        if self.schema != "3dp/scheduled-plan/1" || self.events.len() > l.max_events {
            return Err(fail(
                "invalid_schedule",
                "Unsupported schedule schema or event budget.",
            ));
        }
        if self.sha256 != self.content_hash()? {
            return Err(fail("stale_hash", "Scheduled event order/content changed."));
        }
        match &self.source {
            ScheduleSource::Observed { observation } => {
                observation.validate(l)?;
                if self.events != observation.events {
                    return Err(fail(
                        "chronology_mismatch",
                        "Imported command order, barriers and nominal geometry cannot be changed as recovered intent.",
                    ));
                }
            }
            ScheduleSource::Native { intent } => {
                intent.validate(l)?;
                let mut positions = BTreeMap::new();
                if self.events.len() != intent.paths.len() {
                    return Err(fail(
                        "invalid_schedule",
                        "Every native path must be scheduled exactly once.",
                    ));
                }
                for (index, event) in self.events.iter().enumerate() {
                    let path = intent.paths.get(&event.id).ok_or_else(|| {
                        fail(
                            "invalid_schedule",
                            "Scheduled path is absent from its generating intent.",
                        )
                    })?;
                    if positions.insert(event.id.as_str(), index).is_some()
                        || *event != native_event(path)?
                    {
                        return Err(fail(
                            "invalid_schedule",
                            "A scheduled path duplicates or changes its generating intent.",
                        ));
                    }
                }
                for d in &intent.dependencies {
                    if positions[d.before.as_str()] >= positions[d.after.as_str()] {
                        return Err(fail(
                            "dependency_order",
                            format!("{} must precede {} ({})", d.before, d.after, d.reason),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
    pub fn read(path: &Path, l: &Limits) -> Result<Self, DepositionFailure> {
        let p: Self = read_document(path, l)?;
        p.validate(l)?;
        Ok(p)
    }
    pub fn publish(&self, path: &Path, l: &Limits) -> Result<(), DepositionFailure> {
        self.validate(l)?;
        super::publish(self, path)
    }
}
