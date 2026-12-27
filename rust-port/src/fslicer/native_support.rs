//! Native, explicit bed-pin geometry candidates from a retained box pin.
//! Generation preserves the finished source and existing pins. It proves only
//! its bounded placement/mesh recipe, not deposited rooting, contact process,
//! complete demand coverage, finite-tool removal or physical release.
pub mod removal;

use crate::{
    deposition as d,
    evidence::{self, Artifact},
    manufacturing as m, native_foundation as f, planar as p,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedPinPolicy {
    pub template_object: String,
    pub template_contact_feature: String,
    pub demand_path_ids: Vec<String>,
    /// Additional existing source selectors; existing pre-removal empty-region
    /// constraints are also retained and excluded automatically.
    pub keep_off_features: Vec<String>,
    pub accuracy: p::AccuracyPolicy,
    /// Explicit candidate construction spacing, not a new release-gap rule.
    pub body_separation_mm: f64,
    pub max_positions: u32,
    pub max_pins: u32,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedPinPlacement {
    pub translation_ticks: [i64; 2],
    pub bounds_mm: [[f64; 3]; 2],
    pub mesh_sha256: String,
    /// Intersection with complete demand AABBs only. This is not a coverage
    /// witness, and does not discharge even one native foundation gate.
    pub intersected_demand_paths: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedPinOrigin {
    pub schema: String,
    pub implementation_sha256: String,
    pub parent: Box<m::FrozenPlan>,
    pub original_intent: Artifact,
    pub original_foundation: Artifact,
    pub policy: BedPinPolicy,
    pub demands: Vec<BoundDemand>,
    pub bed: f::BedDomain,
    pub bed_range: [u64; 2],
    pub placements: Vec<BedPinPlacement>,
    pub generated_objects: Vec<m::ManufacturingObject>,
    pub generated_features: Vec<m::Feature>,
    pub scope: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundDemand {
    pub path: d::NativePath,
    /// Exact raw JSON NativePath value in the hash-bound original intent.
    pub source_range: [u64; 2],
}
#[derive(Debug)]
pub struct PreparedBedPins {
    origin: BedPinOrigin,
    meshes: Vec<Vec<u8>>,
}
impl PreparedBedPins {
    pub fn placements(&self) -> &[BedPinPlacement] {
        &self.origin.placements
    }
    pub fn policy(&self) -> &BedPinPolicy {
        &self.origin.policy
    }

    /// Exclusive publication. A failure may retain unselected source files, but
    /// never replaces the accepted source or publishes a usable frozen plan.
    pub fn publish(
        mut self,
        workspace: &Path,
        directory: &Path,
        b: &mut p::WorkBudget,
    ) -> p::Result<m::FrozenPlan> {
        b.checkpoint()?;
        fs::create_dir(directory).map_err(io)?;
        let directory = directory.canonicalize().map_err(io)?;
        for (index, bytes) in self.meshes.iter().enumerate() {
            write_new(&directory.join(format!("pin-{index:04}.stl")), bytes, b)?;
        }
        let (objects, features) = additions(&self.origin, &directory, b)?;
        self.origin.generated_objects = objects;
        self.origin.generated_features = features;
        b.metadata(self.origin.parent.request().declaration())?;
        let mut request = self.origin.parent.request().declaration().clone();
        b.metadata(&(
            &self.origin.generated_objects,
            &self.origin.generated_features,
        ))?;
        request
            .objects
            .extend(self.origin.generated_objects.clone());
        request
            .features
            .extend(self.origin.generated_features.clone());
        // Both documentary FS01 validation and subsequent geometric FS04
        // replay retain this exact provenance; no synthetic CAD record exists.
        let frozen = m::validation_reads::with_budget(request.resources.max_input_bytes, b, |b| {
            m::validation_reads::source_stage_retained(&(&request, &self.origin), b, || {
                m::freeze_generated_support(workspace, request.clone(), self.origin.clone())
                    .map_err(manufacturing)
            })
        })?;
        // Replay the geometry before publication, using the SAME remaining
        // allowance. This does not substitute for actual sections/walls/fill.
        b.temporary(|b| {
            p::section_plan_with_policy(
                &frozen,
                &self.origin.policy.accuracy,
                p::SectionPolicy::DeclaredPinContacts,
                b,
            )?;
            Ok(((), 0))
        })?;
        write_json_new(&directory.join("generation.json"), &self.origin, b)?;
        write_json_new(&directory.join("frozen-plan.json"), &frozen, b)?;
        Ok(frozen)
    }
}
fn err(code: &str, message: impl Into<String>) -> p::PlanarError {
    p::error(code, message)
}
fn io(e: std::io::Error) -> p::PlanarError {
    err("support_io", e.to_string())
}
fn manufacturing(e: m::ManufacturingFailure) -> p::PlanarError {
    err(&e.code, e.message)
}
/// Crate version identity of the support stage; no source text is hashed.
fn identity() -> String {
    evidence::implementation_identity("native_support")
}
fn scope() -> &'static str {
    "native translated retained box pins; source-box underside and conservative body exclusion only; all original model/pins retained; deposited roots/full contact/process/emitted/removal/physical gates remain independent"
}
fn read_bytes(a: &Artifact, max: u64, b: &mut p::WorkBudget) -> p::Result<Vec<u8>> {
    b.checkpoint()?;
    let file = crate::native_slice::resolver::open(&a.path).map_err(io)?;
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() || meta.len() > max {
        return Err(err(
            "resource_budget",
            "Support basis exceeds original document bound",
        ));
    }
    let n = meta.len();
    // Typed parser, input buffer and collection/string overhead before parsing.
    b.charge(
        n.checked_mul(32)
            .ok_or_else(|| err("resource_budget", "Parser size overflow"))?,
        n,
    )?;
    b.input(n)?;
    let cap = usize::try_from(n + 1).map_err(|_| err("resource_budget", "Input size overflow"))?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(cap)
        .map_err(|_| err("resource_budget", "Input allocation"))?;
    file.take(n + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 != n || evidence::digest_bytes(&bytes) != a.sha256 {
        return Err(err("support_source_changed", "Support basis bytes changed"));
    }
    Ok(bytes)
}
fn write_new(path: &Path, bytes: &[u8], b: &mut p::WorkBudget) -> p::Result<()> {
    b.charge(0, bytes.len() as u64 / 64 + 1)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)
}
fn write_json_new(path: &Path, value: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<()> {
    struct Sink<'a> {
        file: fs::File,
        remaining: u64,
        b: &'a mut p::WorkBudget,
    }
    impl Write for Sink<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() as u64 > self.remaining {
                return Err(std::io::Error::other("Support document size limit"));
            }
            self.b
                .charge(0, bytes.len() as u64 / 64 + 1)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            self.file.write_all(bytes)?;
            self.remaining -= bytes.len() as u64;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    let mut sink = Sink {
        file,
        remaining: 16 * 1024 * 1024,
        b,
    };
    serde_json::to_writer(&mut sink, value).map_err(|e| err("support_io", e.to_string()))?;
    sink.file.sync_all().map_err(io)
}

/// Reopen and independently validate the complete original native products.
/// Input, parsing, geometry and replay use the caller's remaining budget.
/// A successful geometry candidate does not discharge any deposition gate.
pub fn prepare_bed_pins(
    intent: &Artifact,
    foundation: &Artifact,
    policy: &BedPinPolicy,
    limits: &d::Limits,
    b: &mut p::WorkBudget,
) -> p::Result<PreparedBedPins> {
    b.temporary(|b| {
        let intent_bytes = read_bytes(
            intent,
            limits.max_document_bytes.min(limits.max_input_bytes),
            b,
        )?;
        let foundation_bytes = read_bytes(
            foundation,
            limits.max_document_bytes.min(limits.max_input_bytes),
            b,
        )?;
        let plan: d::DepositionPlan = serde_json::from_slice(&intent_bytes)
            .map_err(|e| err("support_basis", e.to_string()))?;
        let report: f::FoundationReport = serde_json::from_slice(&foundation_bytes)
            .map_err(|e| err("support_basis", e.to_string()))?;
        let parent = plan
            .manufacturing
            .single()
            .map_err(|e| err(&e.code, e.message))?;
        if parent.request().generated_support().is_some() {
            return Err(err(
                "support_recursion",
                "One generation from an unchanged original source only",
            ));
        }
        source_model(parent.request().declaration())?;
        // Full foundation replay already validates the complete original intent.
        f::verify(&report, &plan, limits, b)?;
        if report.policy.accuracy != policy.accuracy {
            return Err(err(
                "support_accuracy",
                "Use unchanged original foundation accuracy",
            ));
        }
        b.metadata(policy)?;
        let mut ids = BTreeSet::new();
        for id in &policy.demand_path_ids {
            b.charge(256 + id.len() as u64, 1)?;
            if !ids.insert(id)
                || !report.models.iter().any(|w| {
                    w.path_id == *id
                        && matches!(w.classification, f::FoundationClass::Unsupported { .. })
                })
            {
                return Err(err(
                    "support_demand",
                    format!("{id}: select distinct actual unsupported model paths"),
                ));
            }
        }
        let mut demands = Vec::new();
        b.charge(policy.demand_path_ids.len() as u64 * 256, 1)?;
        for id in &policy.demand_path_ids {
            let path = plan
                .paths
                .get(id)
                .ok_or_else(|| err("support_demand", "Absent native path"))?;
            b.metadata(path)?;
            demands.push(BoundDemand {
                path: path.clone(),
                source_range: locate(&intent_bytes, path, b)?,
            });
        }
        let bed_range = locate(&foundation_bytes, &report.bed, b)?;
        let original_meshes = parent
            .request()
            .declaration()
            .objects
            .iter()
            .map(|o| {
                p::load_object(
                    o,
                    &parent.request().declaration().features,
                    &policy.accuracy,
                    b,
                )
            })
            .collect::<p::Result<Vec<_>>>()?;
        let (placements, meshes) =
            derive(parent, &demands, &original_meshes, &report.bed, policy, b)?;
        b.metadata(&(parent, &report.bed, intent, foundation))?;
        let origin = BedPinOrigin {
            schema: "3dp/native-bed-pin-origin/1".into(),
            implementation_sha256: identity(),
            parent: Box::new(parent.clone()),
            original_intent: intent.clone(),
            original_foundation: foundation.clone(),
            policy: policy.clone(),
            demands,
            bed: report.bed.clone(),
            bed_range,
            placements,
            generated_objects: vec![],
            generated_features: vec![],
            scope: scope().into(),
        };
        let before = b.available_bytes()?;
        b.metadata(&origin)?;
        let retained = before - b.available_bytes()?
            + meshes.iter().map(|x| x.capacity() as u64).sum::<u64>()
            + (meshes.capacity() * std::mem::size_of::<Vec<u8>>()) as u64;
        Ok((PreparedBedPins { origin, meshes }, retained))
    })
}

// Only structural checks run before the surrounding FrozenPlan authenticates
// its own hashes. In particular, nested origins refuse before recursive hashing.
fn origin_error(message: &str) -> m::ManufacturingFailure {
    m::ManufacturingFailure {
        code: "support_origin".into(),
        message: message.into(),
        exit_code: 1,
        hint: "Restore the original source and actual native generation record".into(),
    }
}
pub(crate) fn precheck_origin(origin: &BedPinOrigin) -> Result<(), m::ManufacturingFailure> {
    if origin.schema != "3dp/native-bed-pin-origin/1"
        || origin.parent.request().generated_support().is_some()
        || origin.scope != scope()
        || origin.placements.is_empty()
        || origin.placements.len() != origin.generated_objects.len()
        || origin.placements.len().checked_mul(2) != Some(origin.generated_features.len())
    {
        return Err(origin_error("Unsupported/recursive native support origin"));
    }
    Ok(())
}
// FS01 verifies documentary ancestry only after its containing hash checks.
// Geometry replay remains mandatory in FS04 under its existing WorkBudget.
pub(crate) fn verify_declaration(
    request: &m::PlanRequest,
    origin: &BedPinOrigin,
) -> Result<(), m::ManufacturingFailure> {
    precheck_origin(origin)?;
    let reject = origin_error;
    if origin.implementation_sha256 != identity() {
        return Err(reject("Native support implementation changed"));
    }
    origin.parent.verify()?;
    let range_limit = request.resources.max_input_bytes.min(16 * 1024 * 1024);
    if origin.demands.len() != origin.policy.demand_path_ids.len()
        || origin.bed.profile != origin.parent.request().declaration().machine.profile
    {
        return Err(reject("Demand count or original bed profile changed"));
    }
    for (demand, id) in origin.demands.iter().zip(&origin.policy.demand_path_ids) {
        if demand.path.id != *id {
            return Err(reject("Demand path identity changed"));
        }
        check_range(
            &origin.original_intent,
            demand.source_range,
            &demand.path,
            range_limit,
        )
        .map_err(|e| reject(&e.to_string()))?;
    }
    check_range(
        &origin.original_foundation,
        origin.bed_range,
        &origin.bed,
        range_limit,
    )
    .map_err(|e| reject(&e.to_string()))?;
    let parent = origin.parent.request().declaration();
    let mut expected = parent.clone();
    expected.objects.extend(origin.generated_objects.clone());
    expected.features.extend(origin.generated_features.clone());
    if &expected != request {
        return Err(reject(
            "Generated support changed original source/target/objects/features/requirements/profile/budget",
        ));
    }
    for (pin, placement) in origin.generated_objects.iter().zip(&origin.placements) {
        if pin.role != m::ObjectRole::SacrificialPin
            || pin.geometry.artifact.sha256 != placement.mesh_sha256
        {
            return Err(reject(
                "Generated support role or exact mesh identity changed",
            ));
        }
    }
    Ok(())
}

pub(crate) fn verify_source_product(
    plan: &m::FrozenPlan,
    accuracy: &p::AccuracyPolicy,
    meshes: &[p::SurfaceMesh],
    b: &mut p::WorkBudget,
) -> p::Result<()> {
    m::validation_reads::require_zero_read_guard()?;
    let Some(origin) = plan.request().generated_support() else {
        return Ok(());
    };
    b.temporary(|b| {
        if accuracy != &origin.policy.accuracy {
            return Err(err(
                "support_accuracy",
                "Generated support accuracy changed",
            ));
        }
        let (placements, generated_bytes) = derive(
            &origin.parent,
            &origin.demands,
            meshes,
            &origin.bed,
            &origin.policy,
            b,
        )?;
        if placements != origin.placements {
            return Err(err(
                "support_generation",
                "Support placements differ from actual recipe replay",
            ));
        }
        let directory = origin
            .generated_objects
            .first()
            .and_then(|o| o.geometry.artifact.path.parent())
            .ok_or_else(|| err("support_generation", "Missing generated support source"))?;
        let (objects, features) = additions(origin, directory, b)?;
        if objects != origin.generated_objects || features != origin.generated_features {
            return Err(err(
                "support_generation",
                "Support object/contact/feature binding differs from replay",
            ));
        }
        for (object, bytes) in objects.iter().zip(generated_bytes) {
            // FS04 already opened/hashed these exact source artifacts. No IO or
            // profile/source-document parser is permitted in this replay helper.
            let mesh = meshes.iter().find(|m| m.object == *object).ok_or_else(|| {
                err(
                    "support_generation",
                    "Generated mesh was not admitted by FS04",
                )
            })?;
            if object.geometry.artifact.sha256 != evidence::digest_bytes(&bytes)
                || mesh.object.geometry.artifact.sha256 != object.geometry.artifact.sha256
            {
                return Err(err(
                    "support_generation",
                    "Generated source bytes differ from deterministic native STL",
                ));
            }
        }
        Ok(((), 0))
    })
}

// These two specific source records use exact JSON values already emitted by
// the native stage writer. No hand-authored offset or digest supplies authority:
// FS01 reopens the same hash-bound artifact, reserves and compares every byte.
fn locate(bytes: &[u8], value: &impl Serialize, b: &mut p::WorkBudget) -> p::Result<[u64; 2]> {
    b.metadata(value)?;
    let needle = serde_json::to_vec(value).map_err(|e| err("support_basis", e.to_string()))?;
    if needle.is_empty() || needle.len() > bytes.len() {
        return Err(err("support_basis", "Missing exact stage JSON value"));
    }
    b.charge(0, bytes.len() as u64)?;
    let mut found = None;
    for start in 0..=bytes.len() - needle.len() {
        if bytes[start] != needle[0] {
            continue;
        }
        let mut compared = 1;
        while compared < needle.len() && bytes[start + compared] == needle[compared] {
            compared += 1;
        }
        b.charge(0, compared as u64)?;
        if compared == needle.len() {
            if found.replace(start).is_some() {
                return Err(err("support_basis", "Ambiguous original stage value"));
            }
        }
    }
    let first = found.ok_or_else(|| {
        err(
            "support_basis",
            "Original stage must retain exact native JSON value bytes",
        )
    })?;
    Ok([first as u64, needle.len() as u64])
}
fn check_range(
    a: &Artifact,
    range: [u64; 2],
    value: &impl Serialize,
    maximum: u64,
) -> std::io::Result<()> {
    let mut file = crate::native_slice::resolver::open(&a.path)?;
    if range[1] == 0
        || range[1] > maximum
        || range[0]
            .checked_add(range[1])
            .is_none_or(|end| end > file.metadata().map(|m| m.len()).unwrap_or(0))
    {
        return Err(std::io::Error::other("Invalid original stage value extent"));
    }
    m::validation_reads::reserve(
        range[1]
            .checked_mul(2)
            .ok_or_else(|| std::io::Error::other("Source range overflow"))?,
    )?;
    // A caller-rehashed receipt must not make a tiny declared extent allocate
    // an arbitrarily large serialized path before we check its actual length.
    struct BoundedJson {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl Write for BoundedJson {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self
                .bytes
                .len()
                .checked_add(bytes.len())
                .is_none_or(|n| n > self.limit)
            {
                return Err(std::io::Error::other("Original JSON extent changed"));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let limit = usize::try_from(range[1]).map_err(std::io::Error::other)?;
    let mut writer = BoundedJson {
        bytes: Vec::new(),
        limit,
    };
    writer
        .bytes
        .try_reserve_exact(limit)
        .map_err(std::io::Error::other)?;
    serde_json::to_writer(&mut writer, value).map_err(std::io::Error::other)?;
    let expected = writer.bytes;
    if expected.len() as u64 != range[1] {
        return Err(std::io::Error::other("Original JSON extent changed"));
    }
    let mut actual = Vec::new();
    actual
        .try_reserve_exact(limit)
        .map_err(std::io::Error::other)?;
    actual.resize(limit, 0);
    file.seek(SeekFrom::Start(range[0]))?;
    file.read_exact(&mut actual)?;
    if actual != expected {
        return Err(std::io::Error::other("Original demand/bed bytes changed"));
    }
    Ok(())
}

fn grid(q: &p::Quantizer, x: f64) -> p::Result<i64> {
    let t = q.tick(x)?;
    if q.mm(t) != x {
        return Err(err(
            "support_numeric_scope",
            "This construction requires already grid-aligned exact source coordinates",
        ));
    }
    Ok(t)
}
type Box3 = [[i64; 3]; 2];
fn mesh_box(mesh: &p::SurfaceMesh, q: &p::Quantizer) -> p::Result<Box3> {
    let mut out = [[0; 3]; 2];
    for side in 0..2 {
        for axis in 0..3 {
            out[side][axis] = grid(q, mesh.bounds_mm[side][axis])?;
        }
    }
    Ok(out)
}
fn triangle_box(mesh: &p::SurfaceMesh, face: [usize; 3], q: &p::Quantizer) -> p::Result<Box3> {
    let mut bb = [[i64::MAX; 3], [i64::MIN; 3]];
    for i in face {
        for a in 0..3 {
            let t = grid(q, mesh.vertices()[i][a])?;
            bb[0][a] = bb[0][a].min(t);
            bb[1][a] = bb[1][a].max(t);
        }
    }
    Ok(bb)
}
fn separated(a: &Box3, z: &Box3, margin: [i64; 3]) -> bool {
    (0..3).any(|k| a[1][k] + margin[k] <= z[0][k] || z[1][k] + margin[k] <= a[0][k])
}
fn touches(a: &Box3, z: &Box3) -> bool {
    (0..3).all(|k| a[1][k] >= z[0][k] && z[1][k] >= a[0][k])
}
fn ring(bb: &Box3) -> p::Ring {
    p::Ring {
        points: vec![
            p::Point {
                x: bb[0][0],
                y: bb[0][1],
            },
            p::Point {
                x: bb[1][0],
                y: bb[0][1],
            },
            p::Point {
                x: bb[1][0],
                y: bb[1][1],
            },
            p::Point {
                x: bb[0][0],
                y: bb[1][1],
            },
        ],
    }
}
fn template<'a>(
    parent: &'a m::FrozenPlan,
    policy: &BedPinPolicy,
) -> p::Result<(&'a m::ManufacturingObject, &'a m::PinContact)> {
    let object = parent
        .request()
        .declaration()
        .objects
        .iter()
        .find(|x| x.id == policy.template_object && x.role == m::ObjectRole::SacrificialPin)
        .ok_or_else(|| {
            err(
                "support_template",
                "Select an actual sacrificial template object",
            )
        })?;
    let contact = object
        .pin_contacts
        .iter()
        .find(|c| c.pin_feature == policy.template_contact_feature)
        .ok_or_else(|| {
            err(
                "support_template",
                "Select the template's exact existing pin contact",
            )
        })?;
    if !contact.gap_mm.is_finite() || contact.gap_mm <= 0. {
        return Err(err(
            "support_gap",
            "Template needs a positive declared release gap",
        ));
    }
    Ok((object, contact))
}
fn source_model(request: &m::PlanRequest) -> p::Result<&m::ManufacturingObject> {
    if request
        .objects
        .iter()
        .filter(|o| o.role == m::ObjectRole::FinishedModel)
        .count()
        != 1
        || !request
            .objects
            .iter()
            .any(|o| o.role == m::ObjectRole::SacrificialPin)
        || request.objects.iter().any(|o| {
            !matches!(
                o.role,
                m::ObjectRole::FinishedModel | m::ObjectRole::SacrificialPin
            )
        })
    {
        return Err(err(
            "support_scope",
            "Native bed pins require exactly one finished model plus sacrificial pins",
        ));
    }
    request
        .objects
        .iter()
        .find(|o| o.role == m::ObjectRole::FinishedModel)
        .ok_or_else(|| err("support_scope", "One finished model required"))
}

// The collision column includes the body and its open air gap. The intended
// underside at contact_z is excluded by the half-open top, never by tolerance.
fn column_blocked(body: &Box3, obstacle: &Box3, contact_z: i64, separation: i64) -> bool {
    let mut column = *body;
    column[1][2] = contact_z;
    let mut shadow = *obstacle;
    if shadow[0][2] == 0 && shadow[1][2] == 0 {
        // A grounded model's bottom face also blocks its occupied interior.
        shadow[1][2] = contact_z;
    }
    !separated(&column, &shadow, [separation, separation, 0])
}
fn derive(
    parent: &m::FrozenPlan,
    bound_demands: &[BoundDemand],
    meshes: &[p::SurfaceMesh],
    bed: &f::BedDomain,
    policy: &BedPinPolicy,
    b: &mut p::WorkBudget,
) -> p::Result<(Vec<BedPinPlacement>, Vec<Vec<u8>>)> {
    let q = p::Quantizer::new(&policy.accuracy)?;
    if policy.demand_path_ids.is_empty()
        || policy.max_positions == 0
        || policy.max_pins == 0
        || policy.max_pins > policy.max_positions
        || !policy.body_separation_mm.is_finite()
        || policy.body_separation_mm <= 0.
    {
        return Err(err(
            "support_policy",
            "Explicit bounded positions/pins/demand and positive separation required",
        ));
    }
    let sep = grid(&q, policy.body_separation_mm)?;
    let request = parent.request().declaration();
    let model = source_model(request)?;
    let (pin, contact) = template(parent, policy)?;
    if model.geometry.source_to_part != m::IDENTITY || model.geometry.part_to_plate != m::IDENTITY {
        return Err(err(
            "support_scope",
            "Initial source-bound box construction requires the model already in plate coordinates",
        ));
    }
    let template = meshes
        .iter()
        .find(|mesh| mesh.object == *pin)
        .ok_or_else(|| err("support_source", "Missing admitted original pin mesh"))?;
    let bounds = mesh_box(&template, &q)?;
    if bounds[0][2] != 0
        || template.vertices().len() != 8
        || template.triangles().len() != 12
        || template.vertices().iter().any(|v| {
            (0..3).any(|a| v[a] != template.bounds_mm[0][a] && v[a] != template.bounds_mm[1][a])
        })
        || template.component_ids().iter().any(|x| *x != 0)
    {
        return Err(err(
            "support_template",
            "One complete retained bed-rooted rectangular box template required",
        ));
    }
    for face in template.triangles() {
        let bb = triangle_box(&template, *face, &q)?;
        if (0..3).filter(|&a| bb[0][a] == bb[1][a]).count() != 1 {
            return Err(err("support_template", "Template has a non-box face"));
        }
    }
    let source = meshes
        .iter()
        .find(|mesh| mesh.object == *model)
        .ok_or_else(|| err("support_source", "Missing admitted original model mesh"))?;
    let source_bounds = mesh_box(&source, &q)?;
    let gap = grid(&q, contact.gap_mm)?;
    let contact_z = bounds[1][2]
        .checked_add(gap)
        .ok_or_else(|| err("support_numeric_scope", "Contact height overflow"))?;
    if request.layer_policy.is_none() {
        return Err(err(
            "support_profile",
            "Preserve the captured executable layer policy",
        ));
    }
    let mut demands = Vec::new();
    b.charge(policy.demand_path_ids.len() as u64 * 256, 1)?;
    let mut unique = BTreeSet::new();
    for id in &policy.demand_path_ids {
        let path = &bound_demands
            .iter()
            .find(|d| d.path.id == *id)
            .ok_or_else(|| err("support_demand", format!("Missing complete path {id}")))?
            .path;
        if !unique.insert(id)
            || path.object_id != model.id
            || path.role == d::ExtrusionRole::Support
            || path.points.len() < 2
            || q.tick(path.stratum.top_z_mm)? - q.tick(path.bead.height_mm)? != contact_z
        {
            return Err(err(
                "support_demand",
                format!("{id}: demand must be a model path at the exact declared contact plane"),
            ));
        }
        let radius = path.bead.width_mm / 2.;
        if !radius.is_finite() || radius <= 0. {
            return Err(err("support_demand", "Finite actual bead width required"));
        }
        let lo: [f64; 2] = std::array::from_fn(|a| {
            path.points
                .iter()
                .map(|p| p.0[a] - radius)
                .fold(f64::INFINITY, f64::min)
        });
        let hi: [f64; 2] = std::array::from_fn(|a| {
            path.points
                .iter()
                .map(|p| p.0[a] + radius)
                .fold(f64::NEG_INFINITY, f64::max)
        });
        // Outward demand box only chooses candidate locations. It is never a
        // substitute for the final actual-capsule foundation predicate.
        demands.push((id, lo, hi));
    }
    let mut underside = p::PolygonSet::empty();
    let mut obstacles = Vec::new();
    b.charge(
        (source.triangles().len() + request.objects.len()) as u64 * 128,
        1,
    )?;
    obstacles
        .try_reserve_exact(source.triangles().len() + request.objects.len())
        .map_err(|_| err("resource_budget", "Obstacle allocation"))?;
    for face in source.triangles() {
        b.charge(0, 1)?;
        let bb = triangle_box(&source, *face, &q)?;
        if (0..3).filter(|&a| bb[0][a] == bb[1][a]).count() != 1 {
            return Err(err(
                "support_scope",
                "Initial native candidate requires rectilinear source faces; no inferred curved clearance",
            ));
        }
        if bb[0][2] < contact_z {
            obstacles.push(bb);
        }
        let vs = face.map(|i| source.vertices()[i]);
        let normal_z = (vs[1][0] - vs[0][0]) * (vs[2][1] - vs[0][1])
            - (vs[1][1] - vs[0][1]) * (vs[2][0] - vs[0][0]);
        if bb[0][2] == contact_z && bb[1][2] == contact_z && normal_z < 0. {
            // Underside normals point down, hence XY triangles wind CW.
            // Reverse only this derived footprint; source face order is intact.
            let r = p::Ring {
                points: vs
                    .into_iter()
                    .rev()
                    .map(|v| q.point([v[0], v[1]]))
                    .collect::<p::Result<_>>()?,
            };
            let triangle = p::PolygonSet::from_rings(vec![r], &policy.accuracy, b)?;
            underside = if underside.regions.is_empty() {
                triangle
            } else {
                underside
                    .boolean(&triangle, p::BooleanOp::Union, &policy.accuracy, b)?
                    .polygons
            };
        }
    }
    if underside.regions.is_empty() {
        return Err(err(
            "support_gap",
            "Template top plus unchanged gap does not meet a source-derived underside",
        ));
    }
    // Existing pin volumes are excluded as whole boxes, conservatively even
    // for a future more complex retained shape. No original pin is replaced.
    for object in request
        .objects
        .iter()
        .filter(|o| o.role == m::ObjectRole::SacrificialPin)
    {
        let mesh = meshes
            .iter()
            .find(|mesh| mesh.object == *object)
            .ok_or_else(|| err("support_source", "Missing admitted existing pin mesh"))?;
        obstacles.push(mesh_box(&mesh, &q)?);
    }
    b.metadata(&(&policy.keep_off_features, &request.requirements))?;
    let mut keep_off = policy
        .keep_off_features
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    for r in &request.requirements {
        if matches!(r.criterion, m::Criterion::PreserveOpening { .. })
            && matches!(
                r.stage,
                m::AcceptanceStage::AsPrinted | m::AcceptanceStage::DepositedPath
            )
        {
            keep_off.extend(r.feature_ids.iter().cloned());
        }
    }
    let mut exclusions = Vec::new();
    for id in keep_off {
        b.charge(512 + id.len() as u64, 1)?;
        let mapped = parent
            .request()
            .mapped_bounds()
            .iter()
            .find(|x| x.feature_id == id)
            .ok_or_else(|| {
                err(
                    "support_keep_off",
                    format!("{id}: exact source-bound box required"),
                )
            })?;
        let mut bb = [[i64::MAX; 3], [i64::MIN; 3]];
        for v in mapped.plate_corners_mm {
            for a in 0..3 {
                let t = grid(&q, v[a])?;
                bb[0][a] = bb[0][a].min(t);
                bb[1][a] = bb[1][a].max(t);
            }
        }
        if mapped
            .plate_corners_mm
            .iter()
            .any(|v| (0..3).any(|a| v[a] != q.mm(bb[0][a]) && v[a] != q.mm(bb[1][a])))
        {
            return Err(err(
                "support_keep_off",
                "A rotated keep-off cannot be replaced by an enclosing box",
            ));
        }
        exclusions.push(bb);
    }
    let size = [bounds[1][0] - bounds[0][0], bounds[1][1] - bounds[0][1]];
    let mut out = Vec::new();
    let mut meshes = Vec::new();
    b.charge(policy.max_pins as u64 * (8192 + 2048), 1)?;
    out.try_reserve_exact(policy.max_pins as usize)
        .map_err(|_| err("resource_budget", "Pin allocation"))?;
    meshes
        .try_reserve_exact(policy.max_pins as usize)
        .map_err(|_| err("resource_budget", "Mesh allocation"))?;
    let mut positions = 0u32;
    let mut y = source_bounds[0][1] + sep;
    while y + size[1] <= source_bounds[1][1] - sep {
        let mut x = source_bounds[0][0] + sep;
        while x + size[0] <= source_bounds[1][0] - sep {
            b.charge(0, 1)?;
            positions = positions
                .checked_add(1)
                .ok_or_else(|| err("resource_budget", "Position overflow"))?;
            if positions > policy.max_positions {
                return Err(err(
                    "resource_budget",
                    "Native pin position search exhausted its explicit bound",
                ));
            }
            let bb = [[x, y, 0], [x + size[0], y + size[1], bounds[1][2]]];
            x += size[0] + sep;
            let xy = [
                [q.mm(bb[0][0]), q.mm(bb[0][1])],
                [q.mm(bb[1][0]), q.mm(bb[1][1])],
            ];
            b.metadata(&policy.demand_path_ids)?;
            let intersected: Vec<_> = demands
                .iter()
                .filter(|(_, lo, hi)| (0..2).all(|a| xy[0][a] < hi[a] && xy[1][a] > lo[a]))
                .map(|(id, _, _)| (*id).clone())
                .collect();
            if intersected.is_empty() {
                continue;
            }
            b.metadata(&intersected)?;
            if (0..2).any(|a| {
                xy[0][a] < bed.printable_xy_mm[0][a] || xy[1][a] > bed.printable_xy_mm[1][a]
            }) || bed
                .excluded_xy_mm
                .iter()
                .any(|r| (0..2).all(|a| xy[0][a] <= r[1][a] && xy[1][a] >= r[0][a]))
            {
                continue;
            }
            b.charge(0, (obstacles.len() + exclusions.len()) as u64)?;
            let blocked = obstacles
                .iter()
                .any(|o| column_blocked(&bb, o, contact_z, sep));
            // A protected underside forbids a contact even across the air gap.
            let contact_box = [
                [bb[0][0], bb[0][1], contact_z],
                [bb[1][0], bb[1][1], contact_z],
            ];
            if blocked
                || exclusions
                    .iter()
                    .any(|o| touches(&bb, o) || touches(&contact_box, o))
            {
                continue;
            }
            let candidate = p::PolygonSet::from_rings(vec![ring(&bb)], &policy.accuracy, b)?;
            if !candidate
                .boolean(&underside, p::BooleanOp::Difference, &policy.accuracy, b)?
                .polygons
                .regions
                .is_empty()
            {
                continue;
            }
            if out.len() >= policy.max_pins as usize {
                return Err(err(
                    "resource_budget",
                    "Native support output pin bound exhausted",
                ));
            }
            let translation = [bb[0][0] - bounds[0][0], bb[0][1] - bounds[0][1]];
            let bytes = translated_stl(&template, translation, &q, b)?;
            out.push(BedPinPlacement {
                translation_ticks: translation,
                bounds_mm: bb.map(|v| v.map(|t| q.mm(t))),
                mesh_sha256: evidence::digest_bytes(&bytes),
                intersected_demand_paths: intersected,
            });
            meshes.push(bytes);
        }
        y += size[1] + sep;
    }
    if out.is_empty() {
        return Err(err(
            "support_no_candidate",
            "No template placement meets source, bed, keep-off, gap and demand bounds",
        ));
    }
    Ok((out, meshes))
}
fn translated_stl(
    mesh: &p::SurfaceMesh,
    shift: [i64; 2],
    q: &p::Quantizer,
    b: &mut p::WorkBudget,
) -> p::Result<Vec<u8>> {
    // Twelve faces, fixed scientific representation: <8192 bytes including all
    // syntax at the maximum finite f64 exponent. No growing per-token buffer.
    b.charge(8192, 36)?;
    let mut text = String::new();
    text.try_reserve_exact(8192)
        .map_err(|_| err("resource_budget", "STL allocation"))?;
    text.push_str("solid native_bed_pin\n");
    for face in mesh.triangles() {
        text.push_str("facet normal 0 0 0\nouter loop\n");
        for &i in face {
            let v = mesh.vertices()[i];
            let x = q.mm(grid(q, v[0])? + shift[0]);
            let y = q.mm(grid(q, v[1])? + shift[1]);
            q.tick(x)?;
            q.tick(y)?;
            writeln!(text, "vertex {x:.17e} {y:.17e} {:.17e}", v[2])
                .map_err(|e| err("support_mesh", e.to_string()))?;
        }
        text.push_str("endloop\nendfacet\n");
    }
    text.push_str("endsolid native_bed_pin\n");
    if text.len() > 8192 {
        return Err(err("resource_budget", "Fixed STL byte bound exceeded"));
    }
    Ok(text.into_bytes())
}
fn additions(
    origin: &BedPinOrigin,
    directory: &Path,
    b: &mut p::WorkBudget,
) -> p::Result<(Vec<m::ManufacturingObject>, Vec<m::Feature>)> {
    let parent = origin.parent.request().declaration();
    let (_, contact) = template(&origin.parent, &origin.policy)?;
    let model_feature = parent
        .features
        .iter()
        .find(|f| f.id == contact.model_feature)
        .ok_or_else(|| err("support_contact", "Template model contact is absent"))?;
    let model = parent
        .objects
        .iter()
        .find(|o| o.id == model_feature.object_id)
        .ok_or_else(|| err("support_contact", "Template model object is absent"))?;
    let q = p::Quantizer::new(&origin.policy.accuracy)?;
    let token = m::canonical_hash_bounded(&(origin.parent.candidate_sha256(), &origin.policy), b)?;
    let mut objects = Vec::new();
    let mut features = Vec::new();
    b.charge(origin.placements.len() as u64 * 8192, 1)?;
    for (index, pin) in origin.placements.iter().enumerate() {
        let id = format!("native-pin-{}-{index:04}", &token[..16]);
        let pin_feature = format!("{id}:tip");
        let source_feature = format!("{id}:source-contact");
        let geometry = m::Geometry {
            artifact: Artifact {
                path: directory.join(format!("pin-{index:04}.stl")),
                sha256: pin.mesh_sha256.clone(),
            },
            units: "mm".into(),
            source_to_part: m::IDENTITY,
            part_to_plate: m::IDENTITY,
        };
        let top = grid(&q, pin.bounds_mm[1][2])?;
        let source_z = q.mm(top + grid(&q, contact.gap_mm)?);
        let box_feature =
            |id: String, object_id: String, geometry: m::Geometry, min, max, description: &str| {
                m::Feature {
                    id,
                    object_id,
                    description: description.into(),
                    lineage: vec![
                        model_feature.id.clone(),
                        origin.parent.request_sha256().into(),
                    ],
                    mapping: m::FeatureMapping::Direct {
                        geometry,
                        selector: m::Selector::Bounds {
                            min_mm: min,
                            max_mm: max,
                        },
                    },
                }
            };
        // Nonzero selector thickness uses the unchanged regular contact region's
        // source bounds, not a new physical tolerance or a surface-area claim.
        let mapped = origin
            .parent
            .request()
            .mapped_bounds()
            .iter()
            .find(|f| f.feature_id == contact.model_feature)
            .ok_or_else(|| err("support_contact", "Missing mapped template contact"))?;
        let upper = mapped
            .plate_corners_mm
            .iter()
            .map(|v| v[2])
            .fold(f64::NEG_INFINITY, f64::max);
        if upper <= source_z {
            return Err(err(
                "support_contact",
                "Template contact source range does not extend above the exact underside",
            ));
        }
        features.push(box_feature(
            source_feature.clone(),
            model.id.clone(),
            model.geometry.clone(),
            [pin.bounds_mm[0][0], pin.bounds_mm[0][1], source_z],
            [pin.bounds_mm[1][0], pin.bounds_mm[1][1], upper],
            "Native generated contact selection on the unchanged source underside",
        ));
        features.push(box_feature(
            pin_feature.clone(),
            id.clone(),
            geometry.clone(),
            [pin.bounds_mm[0][0], pin.bounds_mm[0][1], q.mm(top - 1)],
            [pin.bounds_mm[1][0], pin.bounds_mm[1][1], q.mm(top + 1)],
            "Actual generated pin top; no deposited footprint authority",
        ));
        objects.push(m::ManufacturingObject {
            id: id.clone(),
            instance_id: format!("{id}:instance"),
            role: m::ObjectRole::SacrificialPin,
            geometry,
            material_id: model.material_id.clone(),
            pin_contacts: vec![m::PinContact {
                model_feature: source_feature,
                pin_feature,
                gap_mm: contact.gap_mm,
                removal_stage: contact.removal_stage,
            }],
        });
    }
    Ok((objects, features))
}

#[cfg(test)]
mod review_tests {
    use super::*;

    #[test]
    fn air_gap_column_catches_lower_lip_but_keeps_exact_contact_plane_open() {
        let q = p::Quantizer::new(&p::AccuracyPolicy::default()).unwrap();
        let bb = |lo: [f64; 3], hi: [f64; 3]| {
            [
                lo.map(|v| q.tick(v).unwrap()),
                hi.map(|v| q.tick(v).unwrap()),
            ]
        };
        let body = bb([109.52, 102., 0.], [111.52, 106., 5.8]);
        let lip = bb([109.28, 101.76, 5.96], [109.4, 106.24, 5.96]);
        let sep = q.tick(0.24).unwrap();
        let contact = q.tick(6.04).unwrap();
        assert!(
            separated(&body, &lip, [sep, sep, 0]),
            "The old body-only exclusion missed this lip"
        );
        assert!(column_blocked(&body, &lip, contact, sep));
        assert!(!column_blocked(
            &body,
            &bb([109.28, 101.76, 6.04], [116., 106.24, 6.04]),
            contact,
            sep
        ));
        assert!(!column_blocked(
            &body,
            &bb([109.28, 101.76, 6.05], [116., 106.24, 6.05]),
            contact,
            sep
        ));
        assert!(
            !column_blocked(
                &body,
                &bb([109., 101.76, 5.96], [109.28, 106.24, 5.96]),
                contact,
                sep
            ),
            "Exact declared XY separation remains allowed"
        );
        assert!(column_blocked(
            &body,
            &bb([109.52, 102., 0.], [111.52, 106., 0.]),
            contact,
            sep
        ));
    }

    #[test]
    fn generator_scope_requires_one_model_and_pins_and_never_ignores_a_second_model() {
        let mut request: m::PlanRequest =
            serde_json::from_slice(include_bytes!("../manufacturing/example/request.json")).unwrap();
        assert_eq!(source_model(&request).unwrap_err().code, "support_scope");
        let mut pin = request.objects[0].clone();
        pin.id = "scope-pin".into();
        pin.instance_id = "scope-pin-instance".into();
        pin.role = m::ObjectRole::SacrificialPin;
        request.objects.push(pin);
        assert_eq!(source_model(&request).unwrap().id, request.objects[0].id);
        let mut second_model = request.objects[0].clone();
        second_model.id = "second-model".into();
        second_model.instance_id = "second-model-instance".into();
        request.objects.push(second_model);
        assert_eq!(source_model(&request).unwrap_err().code, "support_scope");
        request.objects.pop();
        request.objects[0].role = m::ObjectRole::SacrificialPin;
        assert_eq!(source_model(&request).unwrap_err().code, "support_scope");
        let mut unsupported = serde_json::to_value(&request).unwrap();
        unsupported["objects"][0]["role"] = serde_json::json!("auxiliary");
        assert!(
            serde_json::from_value::<m::PlanRequest>(unsupported).is_err(),
            "Current FS01 also refuses roles outside its model/pin vocabulary"
        );
    }
}
