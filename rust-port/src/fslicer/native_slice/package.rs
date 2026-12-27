use super::*;
use crate::evidence;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    path: PathBuf,
    sha256: String,
    bytes: u64,
}
/// A plate has independent targets and child budgets. The owner names only the
/// existing workspace receiving the attempt; it never supplies a merged target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlatePackageBinding {
    pub owner_instance: String,
    pub source_caps: BTreeMap<String, m::ResourceBudget>,
    pub targets: BTreeMap<String, String>,
    pub assemblies: BTreeMap<String, crate::native_plate::AssemblyBinding>,
}
impl PlatePackageBinding {
    pub(super) fn for_plate(plate: &crate::native_plate::FrozenPlate, owner: &str) -> Result<Self> {
        plate.instance(owner)?;
        Ok(Self {
            owner_instance: owner.into(),
            source_caps: plate
                .request()
                .sources
                .iter()
                .map(|(id, source)| {
                    (
                        id.clone(),
                        source.frozen.request().declaration().resources.clone(),
                    )
                })
                .collect(),
            targets: plate
                .request()
                .instances
                .iter()
                .map(|instance| {
                    Ok((
                        instance.id.clone(),
                        plate.target_sha256(&instance.id)?.into(),
                    ))
                })
                .collect::<Result<_>>()?,
            assemblies: plate
                .request()
                .instances
                .iter()
                .map(|instance| (instance.id.clone(), instance.assembly.clone()))
                .collect(),
        })
    }
}

pub(super) fn plate_owner<'a>(
    plate: &'a crate::native_plate::FrozenPlate,
    owner: &str,
) -> Result<&'a m::FrozenPlan> {
    let instance = plate.instance(owner)?;
    plate
        .request()
        .sources
        .get(&instance.source_sha256)
        .map(|s| &s.frozen)
        .ok_or_else(|| {
            fail(
                "package_binding",
                "Missing attempt owner's original source",
                5,
            )
        })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    route: String,
    implementation_sha256: String,
    workspace_layout: m::WorkspaceKind,
    request_sha256: String,
    candidate_sha256: String,
    frozen_plan_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plate: Option<PlatePackageBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bridge_request_sha256: Option<String>,
    members: BTreeMap<String, Member>,
    /// Original absolute identities remain unchanged inside source/plan bytes.
    /// This map locates exact archived bytes without touching those originals.
    sources: BTreeMap<PathBuf, Member>,
    /// Absolute lexical reference (parent + path as written) -> original
    /// canonical identity. Captures relative edges and original symlink aliases.
    aliases: BTreeMap<PathBuf, PathBuf>,
    pipeline_completed: bool,
    selection_eligible: bool,
    gates: Vec<Gate>,
}
#[derive(Debug, Serialize)]
pub struct PackageInspection {
    pub route: &'static str,
    pub package_sha256: String,
    pub request_sha256: String,
    pub candidate_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plate: Option<PlatePackageBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bridge_request_sha256: Option<String>,
    pub byte_integrity_verified: bool,
    pub members_checked: usize,
    pub source_files_checked: usize,
    pub pipeline_completed: bool,
    pub selection_eligible: bool,
    /// True only for the opt-in replay (`read_package`); the hash-only
    /// verification never regenerates a stage.
    pub semantic_replay_verified: bool,
    /// The FS03 byte audit was re-run on the archived native.gcode against the
    /// archived execution.json and reproduced the sealed audit.json.
    pub byte_audit_verified: bool,
    pub gates: Vec<Gate>,
    pub gcode_sha256: String,
    pub workspace_layout: m::WorkspaceKind,
}

/// Semantically reopened products for offline evaluation. Remaining gates are
/// carried separately; opening is not candidate selection or print permission.
pub struct ReopenedNative {
    pub inspection: PackageInspection,
    pub execution: l::ExecutionPlan,
    pub output: l::LoweredOutput,
    pub audit: l::AuditReport,
    pub policy: NativePolicy,
    pub bridge_request: Option<NativeBridgeRequest>,
}

/// Reader-owned admission ceilings, independent of the immutable package.
/// Exceeding either ceiling refuses replay; it never increases the allowance
/// declared by the original request. WorkBudget remains cooperative accounting,
/// not an operating-system memory or preemptive execution limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderResources {
    pub memory_bytes: u64,
    pub wall_time_seconds: u64,
}
impl Default for ReaderResources {
    fn default() -> Self {
        Self {
            memory_bytes: 2 * 1024 * 1024 * 1024,
            wall_time_seconds: 120,
        }
    }
}
impl ReaderResources {
    fn validate(&self) -> Result<()> {
        if self.memory_bytes == 0 || self.wall_time_seconds == 0 {
            return Err(fail(
                "invalid_budget",
                "Reader memory and time ceilings must be positive.",
                2,
            ));
        }
        Ok(())
    }
    pub(super) fn admit(&self, original: &m::ResourceBudget) -> Result<()> {
        self.validate()?;
        if original.memory_bytes > self.memory_bytes
            || original.wall_time_seconds > self.wall_time_seconds
        {
            return Err(fail(
                "resource_budget",
                format!(
                    "Original replay declaration requires {} bytes and {} seconds; reader ceilings are {} bytes and {} seconds. Supply an explicit caller ceiling to admit this unchanged declaration.",
                    original.memory_bytes,
                    original.wall_time_seconds,
                    self.memory_bytes,
                    self.wall_time_seconds
                ),
                1,
            ));
        }
        Ok(())
    }
}

// Same streaming projection pattern as manufacturing::FrozenPlan::read: serde
// skips unknown values instead of building their JSON trees. Keep only resource
// scalars, with an explicit catalogue bound and no retained attacker IDs.
const PROBE_SOURCE_LIMIT: usize = 4096;
const PROBE_BUFFER: usize = 8 * 1024;
const PROBE_SCRATCH: u64 =
    (PROBE_BUFFER + PROBE_SOURCE_LIMIT * std::mem::size_of::<m::ResourceBudget>() * 2) as u64;
const PROBE_CATALOG_ERROR: &str = "native resource probe catalogue limit";

#[derive(Deserialize)]
struct ResourceFields {
    resources: m::ResourceBudget,
}
#[derive(Deserialize)]
struct ChildFrozenProbe {
    request: ChildRequestProbe,
}
#[derive(Deserialize)]
struct ChildRequestProbe {
    declaration: ResourceFields,
}
#[derive(Deserialize)]
struct ChildSourceProbe {
    frozen: ChildFrozenProbe,
}
#[derive(Default)]
struct SourceCaps(Vec<m::ResourceBudget>);
impl<'de> Deserialize<'de> for SourceCaps {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = SourceCaps;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bounded original source catalogue")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut caps = Vec::new();
                while map.next_key::<serde::de::IgnoredAny>()?.is_some() {
                    if caps.len() == PROBE_SOURCE_LIMIT {
                        return Err(serde::de::Error::custom(PROBE_CATALOG_ERROR));
                    }
                    let child: ChildSourceProbe = map.next_value()?;
                    caps.push(child.frozen.request.declaration.resources);
                }
                Ok(SourceCaps(caps))
            }
        }
        de.deserialize_map(Visitor)
    }
}
#[derive(Deserialize)]
struct FrozenResourceProbe {
    request: RequestResourceProbe,
}
#[derive(Deserialize)]
struct RequestResourceProbe {
    declaration: Option<ResourceFields>,
    resources: Option<m::ResourceBudget>,
    #[serde(default)]
    sources: SourceCaps,
}

#[derive(Clone)]
pub(crate) struct ReadStamp {
    bytes: u64,
    sha256: String,
}
impl ReadStamp {
    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }
    pub(crate) fn sha256(&self) -> &str {
        &self.sha256
    }
}
pub(crate) struct ProbedResources {
    pub declared: m::ResourceBudget,
    pub is_plate: bool,
    pub stamp: ReadStamp,
    maximum: u64,
    probe_allocation: u64,
}

// Covers the probe and all subsequent phases from one original start instant.
// This is cooperative admission, not an OS limit or preemptive parser timeout.
pub(crate) struct ReadAdmission {
    started: std::time::Instant,
    wall_seconds: u64,
    reader: ReaderResources,
    reserved: u64,
    probe_reserved: u64,
    settled_probe: u64,
    probe_work: u64,
    settled_probe_work: u64,
    input_left: Option<u64>,
    budget_started: bool,
    original_memory: Option<u64>,
}
impl ReadAdmission {
    pub(crate) fn new(reader: &ReaderResources) -> Result<Self> {
        let started = std::time::Instant::now();
        reader.validate()?;
        if started
            .checked_add(std::time::Duration::from_secs(reader.wall_time_seconds))
            .is_none()
        {
            return Err(fail(
                "invalid_budget",
                "Reader deadline exceeds the host clock range",
                2,
            ));
        }
        Ok(Self {
            started,
            wall_seconds: reader.wall_time_seconds,
            reader: reader.clone(),
            reserved: 0,
            probe_reserved: 0,
            settled_probe: 0,
            probe_work: 0,
            settled_probe_work: 0,
            input_left: None,
            budget_started: false,
            original_memory: None,
        })
    }
    pub(crate) fn checkpoint(&self) -> Result<()> {
        if self.started.elapsed() >= std::time::Duration::from_secs(self.wall_seconds) {
            return Err(fail(
                "resource_budget",
                "Native document admission deadline exhausted",
                1,
            ));
        }
        Ok(())
    }
    fn reserve(&mut self, bytes: u64) -> Result<()> {
        self.checkpoint()?;
        self.reserved = self
            .reserved
            .checked_add(bytes)
            .filter(|n| {
                *n <= self
                    .reader
                    .memory_bytes
                    .min(self.original_memory.unwrap_or(u64::MAX))
            })
            .ok_or_else(|| {
                fail(
                    "resource_budget",
                    "Native document parser reservation exceeds caller/original memory ceiling before full read",
                    1,
                )
            })?;
        Ok(())
    }
    fn file(&self, path: &Path, maximum: u64) -> Result<(fs::File, u64)> {
        self.checkpoint()?;
        if maximum == 0 || maximum > 512 * 1024 * 1024 {
            return Err(fail(
                "invalid_budget",
                "Native document read bound must be 1..512 MiB.",
                2,
            ));
        }
        let file = fs::File::open(path).map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        if len > maximum {
            return Err(fail(
                "resource_budget",
                format!("{} exceeds read budget", path.display()),
                1,
            ));
        }
        Ok((file, len))
    }
    fn probe<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &Path,
        maximum: u64,
        code: &str,
        expected_sha256: Option<&str>,
    ) -> Result<(T, ReadStamp)> {
        let (file, len) = self.file(path, maximum)?;
        // The streaming parser can retain a string scratch buffer as large as
        // this file, plus retained projection strings and the bounded resource
        // vector. Reserve 4x bytes plus fixed scratch before opening serde. No
        // full raw buffer or typed manufacturing tree exists yet.
        let allocation = probe_allocation(len)?;
        self.reserve(allocation)?;
        self.probe_reserved = self
            .probe_reserved
            .checked_add(allocation)
            .ok_or_else(|| fail("resource_budget", "Probe reservation overflow", 1))?;
        self.probe_work = self
            .probe_work
            .checked_add(len)
            .ok_or_else(|| fail("resource_budget", "Probe work overflow", 1))?;
        let mut reader = AdmissionReader {
            file,
            admission: self,
            remaining: len,
            bytes: 0,
            hash: Sha256::new(),
            grew: false,
        };
        let parsed =
            serde_json::from_reader(std::io::BufReader::with_capacity(PROBE_BUFFER, &mut reader));
        // Finish hashing even after a projection error. The selected digest
        // retains precedence over malformed or altered resource declarations.
        // BufReader has already hashed any prefetched bytes before it drops.
        let mut buffer = [0u8; PROBE_BUFFER];
        let drained = (|| -> std::io::Result<()> {
            while reader.read(&mut buffer)? != 0 {}
            Ok(())
        })();
        reader.admission.checkpoint()?;
        if reader.grew || reader.bytes != len {
            return Err(fail(
                "stale_hash",
                "Document length changed during resource probe",
                5,
            ));
        }
        drained.map_err(io)?;
        let stamp = ReadStamp {
            bytes: len,
            sha256: evidence::hex_lower(&reader.hash.finalize()),
        };
        if expected_sha256.is_some_and(|expected| expected != stamp.sha256) {
            return Err(fail("stale_hash", "Selected native document changed", 5));
        }
        let value: T = parsed.map_err(|e| {
            if e.to_string().contains(PROBE_CATALOG_ERROR) {
                fail(
                    "resource_budget",
                    "Original source catalogue exceeds bounded resource probe",
                    1,
                )
            } else {
                fail(code, e.to_string(), 2)
            }
        })?;
        Ok((value, stamp))
    }
    pub(crate) fn resources(
        &mut self,
        path: &Path,
        limits: &d::Limits,
        code: &str,
        expected_sha256: Option<&str>,
    ) -> Result<ProbedResources> {
        self.validate_limits(limits)?;
        let (probe, stamp): (FrozenResourceProbe, ReadStamp) =
            self.probe(path, limits.max_document_bytes, code, expected_sha256)?;
        self.admit_request(probe.request, stamp, limits, code)
    }
    /// External plate-plan documents hold alias -> Artifact references, not
    /// embedded child plans. Stream only their top-level resources; the typed
    /// adapter validates aliases/instances after admission.
    pub(crate) fn request_resources(
        &mut self,
        path: &Path,
        limits: &d::Limits,
        code: &str,
    ) -> Result<ProbedResources> {
        self.validate_limits(limits)?;
        let (request, stamp): (ResourceFields, _) =
            self.probe(path, limits.max_document_bytes, code, None)?;
        self.admit_request(
            RequestResourceProbe {
                declaration: None,
                resources: Some(request.resources),
                sources: SourceCaps::default(),
            },
            stamp,
            limits,
            code,
        )
    }
    pub(crate) fn validate_limits(&self, limits: &d::Limits) -> Result<()> {
        d::limits(limits).map_err(|e| fail("invalid_limits", e.message, 2))?;
        if limits.max_document_bytes > 512 * 1024 * 1024 {
            return Err(fail(
                "invalid_limits",
                "Native document read bound must be 1..512 MiB",
                2,
            ));
        }
        self.checkpoint()
    }
    fn admit_request(
        &mut self,
        request: RequestResourceProbe,
        stamp: ReadStamp,
        limits: &d::Limits,
        code: &str,
    ) -> Result<ProbedResources> {
        let (declared, is_plate) = match (request.declaration, request.resources) {
            (Some(single), None) if request.sources.0.is_empty() => (single.resources, false),
            (None, Some(plate)) => (plate, true),
            _ => {
                return Err(fail(
                    code,
                    "Ambiguous or absent original resource declaration",
                    2,
                ));
            }
        };
        if request.sources.0.len() > limits.max_features {
            return Err(fail(
                "resource_budget",
                "Source catalogue exceeds reader feature ceiling",
                1,
            ));
        }
        self.reader.admit(&declared)?;
        // The first original owns the whole operation, like input and memory.
        // Later alias children retain their own validations but do not shorten
        // the plate deadline; embedded children have the same semantics.
        if self.original_memory.is_none() {
            self.wall_seconds = self.wall_seconds.min(declared.wall_time_seconds);
        }
        self.checkpoint()?;
        for child in &request.sources.0 {
            self.reader.admit(child)?;
        }
        if stamp.bytes > declared.max_input_bytes || stamp.bytes > declared.memory_bytes {
            return Err(fail(
                "resource_budget",
                "Source document exceeds original input/memory allowance before full read",
                1,
            ));
        }
        // Preserve FrozenPlan::read's original 16 MiB document ceiling for
        // single originals, independently of an enclosing plate's larger cap.
        let original_document_cap = if is_plate { u64::MAX } else { 16 * 1024 * 1024 };
        let maximum = limits
            .max_document_bytes
            .min(original_document_cap)
            .min(limits.max_input_bytes)
            .min(declared.max_input_bytes)
            .min(declared.memory_bytes);
        if stamp.bytes > maximum {
            return Err(fail(
                "resource_budget",
                "Source document exceeds original or caller read budget before full read",
                1,
            ));
        }
        self.input_left
            .get_or_insert(declared.max_input_bytes.min(limits.max_input_bytes));
        self.original_memory.get_or_insert(declared.memory_bytes);
        let probe_allocation = probe_allocation(stamp.bytes)?;
        Ok(ProbedResources {
            declared,
            is_plate,
            stamp,
            maximum,
            probe_allocation,
        })
    }
    /// Create exactly one operation budget. Child probes share it; neither a
    /// later alias nor a smaller child can reset the plate's remaining input.
    pub(crate) fn budget(&mut self, declared: &m::ResourceBudget) -> Result<p::WorkBudget> {
        self.checkpoint()?;
        if self.budget_started {
            return Err(fail(
                "invalid_budget",
                "Native read admission already owns an operation budget",
                2,
            ));
        }
        let mut bounded = declared.clone();
        bounded.max_input_bytes = bounded.max_input_bytes.min(self.remaining_input_bytes()?);
        let mut budget = p::WorkBudget::new(&bounded)?;
        self.tighten_budget(&mut budget)?;
        budget.charge(self.reserved, self.probe_work)?;
        self.settled_probe = self.probe_reserved;
        self.settled_probe_work = self.probe_work;
        self.budget_started = true;
        Ok(budget)
    }
    pub(crate) fn tighten_budget(&self, budget: &mut p::WorkBudget) -> Result<()> {
        self.checkpoint()?;
        budget
            .tighten_deadline(self.started + std::time::Duration::from_secs(self.wall_seconds))?;
        Ok(())
    }
    /// Remaining request/alias bytes for the consumer's ONE outer FS01 read
    /// scope. Call after all typed_probed reads; nested child scopes retain
    /// their own original caps on this same allowance.
    pub(crate) fn remaining_input_bytes(&self) -> Result<u64> {
        self.checkpoint()?;
        self.input_left
            .ok_or_else(|| fail("invalid_budget", "Probe original resources first", 2))
    }
    /// Bind a source Artifact's digest and the probe/read race, then charge
    /// this document once against the shared input allowance. Each child's
    /// parser also fits its OWN memory declaration, independently of plate cap.
    pub(crate) fn typed_probed<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &Path,
        probe: &ProbedResources,
        expected_sha256: Option<&str>,
        budget: &mut p::WorkBudget,
        code: &str,
    ) -> Result<(T, Vec<u8>)> {
        self.tighten_budget(budget)?;
        if expected_sha256.is_some_and(|sha| sha != probe.stamp.sha256) {
            return Err(fail("stale_hash", "Selected original source changed", 5));
        }
        let allocation = typed_allocation(probe.stamp.bytes)?;
        if allocation
            .checked_add(probe.probe_allocation)
            .is_none_or(|n| n > probe.declared.memory_bytes)
        {
            return Err(fail(
                "resource_budget",
                "Original child cannot admit parser reservation before full read",
                1,
            ));
        }
        let left = self
            .remaining_input_bytes()?
            .checked_sub(probe.stamp.bytes)
            .ok_or_else(|| {
                fail(
                    "resource_budget",
                    "Request and source documents exceed aggregate input allowance",
                    1,
                )
            })?;
        // Probes after budget creation were bounded by the caller immediately.
        // Settle their retained charges into the same original operation budget.
        budget.charge(
            self.probe_reserved - self.settled_probe,
            self.probe_work - self.settled_probe_work,
        )?;
        self.settled_probe = self.probe_reserved;
        self.settled_probe_work = self.probe_work;
        budget.input(probe.stamp.bytes)?;
        self.input_left = Some(left);
        self.typed(path, probe.maximum, Some(&probe.stamp), budget, code)
    }
    pub(crate) fn typed<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &Path,
        maximum: u64,
        expected: Option<&ReadStamp>,
        budget: &mut p::WorkBudget,
        code: &str,
    ) -> Result<(T, Vec<u8>)> {
        let (file, len) = self.file(path, maximum)?;
        if expected.is_some_and(|s| s.bytes != len) {
            return Err(fail(
                "stale_hash",
                "Document changed between probe and full read",
                5,
            ));
        }
        let raw = len
            .checked_add(1)
            .ok_or_else(|| fail("resource_budget", "Raw document allocation overflow", 1))?;
        let allocation = typed_allocation(len)?;
        self.reserve(allocation)?;
        // Raw plus 16x typed-tree/parser storage is reserved BEFORE either
        // allocation. Retain the charge through the operation, not after parse.
        if allocation > budget.available_bytes()? {
            return Err(fail(
                "resource_budget",
                "Original declaration cannot admit parser reservation before full read",
                1,
            ));
        }
        budget.charge(allocation, len)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(
                usize::try_from(raw)
                    .map_err(|_| fail("resource_budget", "Document exceeds address space", 1))?,
            )
            .map_err(|e| fail("resource_budget", e.to_string(), 1))?;
        let mut reader = AdmissionReader {
            file,
            admission: self,
            remaining: len,
            bytes: 0,
            hash: Sha256::new(),
            grew: false,
        };
        let read_result = reader.read_to_end(&mut bytes);
        reader.admission.checkpoint()?;
        if reader.grew {
            return Err(fail("stale_hash", "Document grew during full read", 5));
        }
        read_result.map_err(io)?;
        let sha = evidence::hex_lower(&reader.hash.finalize());
        if bytes.len() as u64 != len || expected.is_some_and(|s| s.sha256 != sha) {
            return Err(fail(
                "stale_hash",
                "Document changed between probe and full read",
                5,
            ));
        }
        let parsed = serde_json::from_slice(&bytes);
        self.checkpoint()?;
        budget.checkpoint()?;
        let value = parsed.map_err(|e| fail(code, e.to_string(), 2))?;
        Ok((value, bytes))
    }
    /// One additional original document in the already probed single-source
    /// operation. Policy and bridge requests spend the SAME input allowance
    /// as the frozen plan; neither starts a new clock or parser budget.
    pub(crate) fn typed_input<T: serde::de::DeserializeOwned>(
        &mut self,
        path: &Path,
        maximum: u64,
        budget: &mut p::WorkBudget,
        code: &str,
    ) -> Result<(T, Vec<u8>)> {
        self.tighten_budget(budget)?;
        let maximum = maximum.min(self.remaining_input_bytes()?);
        if maximum == 0 {
            return Err(fail(
                "resource_budget",
                "Original input allowance is exhausted",
                1,
            ));
        }
        let (_, bytes) = self.file(path, maximum)?;
        let left = self
            .remaining_input_bytes()?
            .checked_sub(bytes)
            .ok_or_else(|| {
                fail(
                    "resource_budget",
                    "Original inputs exceed aggregate allowance",
                    1,
                )
            })?;
        budget.input(bytes)?;
        self.input_left = Some(left);
        let result = self.typed(path, bytes.max(1), None, budget, code)?;
        if result.1.len() as u64 != bytes {
            return Err(fail(
                "stale_hash",
                "Original input length changed during read",
                5,
            ));
        }
        Ok(result)
    }
    fn member<T: serde::de::DeserializeOwned>(
        &mut self,
        base: &Path,
        item: &Member,
        maximum: u64,
        budget: &mut p::WorkBudget,
        code: &str,
    ) -> Result<T> {
        self.typed(
            &local_path(base, item)?,
            maximum,
            Some(&ReadStamp {
                bytes: item.bytes,
                sha256: item.sha256.clone(),
            }),
            budget,
            code,
        )
        .map(|(v, _)| v)
    }
}
fn probe_allocation(bytes: u64) -> Result<u64> {
    bytes
        .checked_mul(4)
        .and_then(|n| n.checked_add(PROBE_SCRATCH))
        .ok_or_else(|| fail("resource_budget", "Probe allocation overflow", 1))
}
fn typed_allocation(bytes: u64) -> Result<u64> {
    bytes
        .checked_add(1)
        .and_then(|n| n.checked_mul(17))
        .ok_or_else(|| fail("resource_budget", "Typed document allocation overflow", 1))
}
struct AdmissionReader<'a> {
    file: fs::File,
    admission: &'a ReadAdmission,
    remaining: u64,
    bytes: u64,
    hash: Sha256,
    grew: bool,
}
impl Read for AdmissionReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.admission
            .checkpoint()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::TimedOut, e.message))?;
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut extra = [0u8; 1];
            if self.file.read(&mut extra)? == 0 {
                return Ok(0);
            }
            self.grew = true;
            return Err(std::io::Error::other("Document grew past admitted length"));
        }
        let maximum = buffer
            .len()
            .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
        let count = self.file.read(&mut buffer[..maximum])?;
        self.remaining -= count as u64;
        self.bytes += count as u64;
        self.hash.update(&buffer[..count]);
        Ok(count)
    }
}

#[derive(Deserialize)]
struct ManifestProbe {
    schema: String,
    route: String,
    #[serde(default)]
    plate: Option<serde::de::IgnoredAny>,
    frozen_plan_sha256: String,
    members: FrozenMember,
}
struct FrozenMember(Option<Member>);
impl<'de> Deserialize<'de> for FrozenMember {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(field_identifier)]
        enum Key {
            #[serde(rename = "frozen-plan.json")]
            Frozen,
            #[serde(other)]
            Other,
        }
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = FrozenMember;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bounded native members with frozen-plan.json")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut frozen = None;
                while let Some(key) = map.next_key::<Key>()? {
                    match key {
                        Key::Frozen => {
                            if frozen.is_some() {
                                return Err(serde::de::Error::duplicate_field("frozen-plan.json"));
                            }
                            frozen = Some(map.next_value()?);
                        }
                        Key::Other => {
                            map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(FrozenMember(frozen))
            }
        }
        de.deserialize_map(Visitor)
    }
}

pub fn inspect_package(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
) -> Result<PackageInspection> {
    read_package(directory, expected_sha256, limits).map(|p| p.inspection)
}
pub fn inspect_package_with_resources(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
) -> Result<PackageInspection> {
    read_package_with_resources(directory, expected_sha256, limits, resources).map(|p| p.inspection)
}

/// Explicit caller admission limits for the CLI package reader. Policy limits
/// stay bound to the generating package; a package cannot raise reader limits.
pub fn read_limits(path: &Path) -> Result<d::Limits> {
    serde_json::from_slice(&read(path, 1024 * 1024)?)
        .map_err(|e| fail("invalid_limits", e.to_string(), 2))
}
pub fn read_reader_resources(path: &Path) -> Result<ReaderResources> {
    let resources: ReaderResources = serde_json::from_slice(&read(path, 1024 * 1024)?)
        .map_err(|e| fail("invalid_budget", e.to_string(), 2))?;
    resources.validate()?;
    Ok(resources)
}

pub(super) fn read(path: &Path, max: u64) -> Result<Vec<u8>> {
    if max == 0 || max > 512 * 1024 * 1024 {
        return Err(fail(
            "invalid_budget",
            "Native document read bound must be 1..512 MiB.",
            2,
        ));
    }
    let file = fs::File::open(path).map_err(io)?;
    if file.metadata().map_err(io)?.len() > max {
        return Err(fail(
            "resource_budget",
            format!("{} exceeds read budget", path.display()),
            1,
        ));
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 > max {
        return Err(fail(
            "resource_budget",
            "File grew past its byte budget.",
            1,
        ));
    }
    Ok(bytes)
}
pub(super) fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(io)
}
pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let mut bytes =
        serde_json::to_vec_pretty(value).map_err(|e| fail("invalid_document", e.to_string(), 2))?;
    bytes.push(b'\n');
    write(path, &bytes)
}
fn member(base: &Path, path: &Path) -> Result<Member> {
    let artifact = evidence::artifact(path).map_err(io)?;
    Ok(Member {
        path: path
            .strip_prefix(base)
            .map_err(|_| fail("package_path", "Member outside attempt", 5))?
            .to_path_buf(),
        sha256: artifact.sha256,
        bytes: fs::metadata(path).map_err(io)?.len(),
    })
}
fn artifacts(value: &Value, result: &mut Vec<evidence::Artifact>) -> Result<()> {
    match value {
        Value::Object(map) => {
            if map.get("path").is_some_and(Value::is_string)
                && map.get("sha256").is_some_and(Value::is_string)
            {
                result.push(
                    serde_json::from_value(value.clone())
                        .map_err(|e| fail("invalid_artifact", e.to_string(), 2))?,
                );
            }
            // Metadata alongside an artifact can itself bind other sources.
            for v in map.values() {
                artifacts(v, result)?;
            }
        }
        Value::Array(values) => {
            for v in values {
                artifacts(v, result)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn document(bytes: &[u8], path: &Path) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    match path.extension().and_then(|v| v.to_str()) {
        Some("json") => serde_json::from_str(text).ok(),
        Some("toml") => toml::from_str::<toml::Value>(text)
            .ok()
            .and_then(|v| serde_json::to_value(v).ok()),
        Some("md" | "markdown") => {
            let re = regex::Regex::new(r"(?ms)^```json\s*$\n?(.*?)^```\s*$").ok()?;
            let blocks = re.captures_iter(text).collect::<Vec<_>>();
            if blocks.len() != 1 {
                None
            } else {
                serde_json::from_str(&blocks[0][1]).ok()
            }
        }
        _ => None,
    }
}
/// Source graph capture is bounded by the declared input allowance. Duplicate
/// bytes are stored once, while distinct original path identities are retained.
/// Full nested closure can exceed FS01's counted input set (e.g. every CAD
/// export/report reference). The original total allowance still applies: a
/// successfully frozen plan can honestly exceed the later archive bound.
pub(super) fn archive_sources(base: &Path, frozen: &m::FrozenPlan, maximum: u64) -> Result<Value> {
    let mut budget = p::WorkBudget::new(&frozen.request().declaration().resources)?;
    source_graph(Some(base), &[frozen], maximum, maximum, &mut budget)
}

pub(super) fn archive_plate_sources(
    base: &Path,
    plate: &crate::native_plate::FrozenPlate,
    limits: &d::Limits,
    budget: &mut p::WorkBudget,
) -> Result<Value> {
    source_graph(
        Some(base),
        &plate
            .request()
            .sources
            .values()
            .map(|s| &s.frozen)
            .collect::<Vec<_>>(),
        plate.request().resources.max_input_bytes,
        limits.max_document_bytes,
        budget,
    )
}

/// Traverse the same graph for capture and archived-source replay. Each child's
/// closure must fit its unchanged cap; shared canonical files are read and
/// charged once against the explicit aggregate. Deduplicating blobs by digest
/// does not collapse distinct original path identities or mint an input credit.
fn source_graph(
    destination: Option<&Path>,
    children: &[&m::FrozenPlan],
    maximum: u64,
    document_maximum: u64,
    budget: &mut p::WorkBudget,
) -> Result<Value> {
    let mut sources: BTreeMap<PathBuf, Member> = BTreeMap::new();
    let mut edges: BTreeMap<PathBuf, Vec<evidence::Artifact>> = BTreeMap::new();
    let mut blobs = BTreeSet::new();
    let mut aliases = BTreeMap::new();
    let mut total = 0u64;
    if let Some(base) = destination {
        fs::create_dir(base.join("sources")).map_err(io)?;
    }
    for frozen in children {
        let binding = frozen.request().source_binding();
        let child_maximum = frozen.request().declaration().resources.max_input_bytes;
        let mut initial = binding.records.clone();
        initial.extend(binding.intent_documents.clone());
        initial.push(binding.accepted_nominal.clone());
        artifacts(&json!(frozen.request().declaration()), &mut initial)?;
        if let Some(origin) = frozen.request().generated_support() {
            artifacts(&json!(origin), &mut initial)?;
        }
        budget.metadata(&initial)?;
        let mut queue = initial
            .into_iter()
            .map(|a| (a, PathBuf::new()))
            .collect::<Vec<_>>();
        let mut visited = BTreeSet::new();
        let mut child_total = 0u64;
        while let Some((a, parent)) = queue.pop() {
            budget.checkpoint()?;
            if sources.len() >= 4096 || queue.len() > 16384 {
                return Err(fail(
                    "resource_budget",
                    "Source reference graph exceeds bounded native archive size.",
                    1,
                ));
            }
            let written = parent.join(&a.path);
            let reference = super::resolver::normalized(&written).map_err(io)?;
            // Outside replay, canonicalize actual spelling before lexical
            // normalization (directory symlink/../x has filesystem semantics).
            let path = super::resolver::identity(&written).map_err(io)?;
            if aliases
                .insert(reference, path.clone())
                .is_some_and(|old| old != path)
            {
                return Err(fail(
                    "source_alias_changed",
                    "One source reference resolves to conflicting identities",
                    5,
                ));
            }
            aliases.insert(path.clone(), path.clone());
            if let Some(prior) = sources.get(&path) {
                if prior.sha256 != a.sha256 {
                    return Err(fail("stale_hash", "One source has conflicting hashes.", 5));
                }
            }
            if !visited.insert(path.clone()) {
                continue;
            }
            let bytes_len = if let Some(prior) = sources.get(&path) {
                prior.bytes
            } else {
                super::resolver::metadata(&path).map_err(io)?.len()
            };
            child_total = child_total
                .checked_add(bytes_len)
                .ok_or_else(|| fail("resource_budget", "Child archive input overflow", 1))?;
            if child_total > child_maximum {
                return Err(fail(
                    "resource_budget",
                    "Source archive exceeds original child input allowance.",
                    1,
                ));
            }
            if !sources.contains_key(&path) {
                total = total
                    .checked_add(bytes_len)
                    .ok_or_else(|| fail("resource_budget", "Archive input overflow", 1))?;
                if total > maximum {
                    return Err(fail(
                        "resource_budget",
                        "Source archive exceeds frozen total input allowance.",
                        1,
                    ));
                }
                let is_document = matches!(
                    path.extension().and_then(|v| v.to_str()),
                    Some("json" | "toml" | "md" | "markdown")
                );
                if is_document && bytes_len > document_maximum.min(child_maximum) {
                    return Err(fail(
                        "resource_budget",
                        "Source document exceeds archive parse allowance.",
                        1,
                    ));
                }
                // Bound raw input and JSON/TOML parser scratch BEFORE reading.
                // Retain the charge conservatively through this operation,
                // including cached nested edges; no temporary credit escapes.
                let allocation = bytes_len
                    .checked_add(1)
                    .and_then(|n| n.checked_mul(if is_document { 16 } else { 1 }))
                    .ok_or_else(|| {
                        fail("resource_budget", "Archive parser allocation overflow", 1)
                    })?;
                if allocation > frozen.request().declaration().resources.memory_bytes {
                    return Err(fail(
                        "resource_budget",
                        "Archive parser exceeds original child memory allowance",
                        1,
                    ));
                }
                budget.charge(allocation, bytes_len)?;
                let bytes = read(
                    &super::resolver::physical(&path).map_err(io)?,
                    bytes_len.max(1),
                )?;
                if bytes.len() as u64 != bytes_len || evidence::digest_bytes(&bytes) != a.sha256 {
                    return Err(fail("stale_hash", format!("{} changed", path.display()), 5));
                }
                let mut nested = Vec::new();
                if let Some(value) = document(&bytes, &path) {
                    artifacts(&value, &mut nested)?;
                }
                let relative = PathBuf::from(format!("sources/{}", a.sha256));
                if let Some(base) = destination {
                    if blobs.insert(a.sha256.clone()) {
                        write(&base.join(&relative), &bytes)?;
                    }
                }
                edges.insert(path.clone(), nested);
                sources.insert(
                    path.clone(),
                    Member {
                        path: relative,
                        sha256: a.sha256,
                        bytes: bytes_len,
                    },
                );
            }
            budget.metadata(&edges[&path])?;
            queue.extend(
                edges[&path]
                    .iter()
                    .cloned()
                    .map(|child| (child, path.parent().unwrap().to_path_buf())),
            );
        }
    }
    let graph = json!({"sources":sources,"aliases":aliases});
    budget.metadata(&graph)?;
    Ok(graph)
}

pub(super) fn seal(
    base: &Path,
    frozen: &m::FrozenPlan,
    sources: Value,
    prepared: &PreparedNative,
    limits: &d::Limits,
    bridge_request_sha256: Option<&str>,
) -> Result<evidence::Artifact> {
    seal_products(
        base,
        frozen.request().source_binding().layout,
        frozen.request_sha256(),
        frozen.candidate_sha256(),
        None,
        bridge_request_sha256,
        sources,
        &prepared.execution,
        &prepared.output,
        &prepared.audit,
        &prepared.gates,
        limits,
    )
}

pub(super) fn seal_plate(
    base: &Path,
    frozen: &crate::native_plate::FrozenPlate,
    owner: &str,
    sources: Value,
    prepared: &PreparedPlate,
    limits: &d::Limits,
) -> Result<evidence::Artifact> {
    let binding = PlatePackageBinding::for_plate(frozen, owner)?;
    seal_products(
        base,
        plate_owner(frozen, owner)?
            .request()
            .source_binding()
            .layout,
        frozen.request_sha256(),
        frozen.candidate_sha256(),
        Some(binding),
        None,
        sources,
        &prepared.route.execution,
        &prepared.route.output,
        &prepared.route.audit,
        &prepared.route.gates,
        limits,
    )
}

fn seal_products(
    base: &Path,
    layout: m::WorkspaceKind,
    request_sha256: &str,
    candidate_sha256: &str,
    plate: Option<PlatePackageBinding>,
    bridge_request_sha256: Option<&str>,
    sources: Value,
    execution: &l::ExecutionPlan,
    output: &l::LoweredOutput,
    audit: &l::AuditReport,
    gates: &[Gate],
    limits: &d::Limits,
) -> Result<evidence::Artifact> {
    write(&base.join("native.gcode"), output.gcode.as_bytes())?;
    write_json(&base.join("subspans.json"), &output.sidecar)?;
    // Audit the final file's exact bytes, not only the in-memory emitter result.
    let reopened = l::audit(
        execution,
        &read(&base.join("native.gcode"), limits.max_input_bytes)?,
        &output.sidecar,
        limits,
    )?;
    if reopened != *audit {
        return Err(fail(
            "audit_mismatch",
            "Final file differs from the composed output audit.",
            5,
        ));
    }
    let mut members = BTreeMap::new();
    for entry in fs::read_dir(base).map_err(io)? {
        let entry = entry.map_err(io)?;
        if entry.file_type().map_err(io)?.is_file() {
            let name = entry
                .file_name()
                .to_str()
                .ok_or_else(|| fail("package_path", "Non UTF-8 package member.", 2))?
                .to_owned();
            members.insert(name, member(base, &entry.path())?);
        }
    }
    if let Some(binding) = &plate {
        for id in binding.targets.keys() {
            let prefix = format!("instance-{}", evidence::digest_bytes(id.as_bytes()));
            for entry in fs::read_dir(base.join(&prefix)).map_err(io)? {
                let entry = entry.map_err(io)?;
                if !entry.file_type().map_err(io)?.is_file() {
                    return Err(fail(
                        "package_path",
                        "Instance stages must be regular files",
                        5,
                    ));
                }
                let item = member(base, &entry.path())?;
                let name = item
                    .path
                    .to_str()
                    .ok_or_else(|| fail("package_path", "Non UTF-8 stage path", 2))?
                    .to_owned();
                members.insert(name, item);
            }
        }
    }
    if bridge_request_sha256.is_some_and(|sha| {
        members
            .get("bridge-request.json")
            .is_none_or(|member| member.sha256 != sha)
    }) || bridge_request_sha256.is_none() && members.contains_key("bridge-request.json")
    {
        return Err(fail(
            "package_binding",
            "Bridge request member and selected input bytes differ",
            5,
        ));
    }
    let manifest = Manifest {
        schema: if plate.is_some() {
            "3dp/native-route-package/2"
        } else {
            "3dp/native-route-package/1"
        }
        .into(),
        route: "fslicer".into(),
        implementation_sha256: implementation_identity(),
        workspace_layout: layout,
        request_sha256: request_sha256.into(),
        candidate_sha256: candidate_sha256.into(),
        frozen_plan_sha256: members["frozen-plan.json"].sha256.clone(),
        plate,
        bridge_request_sha256: bridge_request_sha256.map(str::to_owned),
        members,
        sources: serde_json::from_value(sources["sources"].clone())
            .map_err(|e| fail("invalid_document", e.to_string(), 2))?,
        aliases: serde_json::from_value(sources["aliases"].clone())
            .map_err(|e| fail("invalid_document", e.to_string(), 2))?,
        pipeline_completed: true,
        selection_eligible: gates.is_empty(),
        gates: gates.to_vec(),
    };
    write_json(&base.join("native-package.json"), &manifest)?;
    evidence::artifact(&base.join("native-package.json")).map_err(io)
}
fn local_path(base: &Path, item: &Member) -> Result<PathBuf> {
    if item
        .path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
        || item.path.as_os_str().is_empty()
    {
        return Err(fail(
            "package_path",
            "Package members must be relative normal paths.",
            5,
        ));
    }
    let path = base.join(&item.path);
    // Refuse symlink members, including a sources/ parent symlink.
    let mut cursor = base.to_path_buf();
    for component in item.path.components() {
        cursor.push(component.as_os_str());
        if fs::symlink_metadata(&cursor)
            .map_err(io)?
            .file_type()
            .is_symlink()
        {
            return Err(fail(
                "package_path",
                "Native packages do not follow symbolic links.",
                5,
            ));
        }
    }
    Ok(path)
}
/// Integrity-only inventory walk uses fixed scratch, never a full stage buffer.
fn verify_member(
    base: &Path,
    item: &Member,
    maximum: u64,
    budget: &mut p::WorkBudget,
) -> Result<()> {
    budget.checkpoint()?;
    if maximum == 0 || maximum > 512 * 1024 * 1024 {
        return Err(fail(
            "invalid_budget",
            "Native document read bound must be 1..512 MiB.",
            2,
        ));
    }
    if item.bytes > maximum {
        return Err(fail(
            "resource_budget",
            "Package member exceeds read allowance.",
            1,
        ));
    }
    let file = fs::File::open(local_path(base, item)?).map_err(io)?;
    if file.metadata().map_err(io)?.len() != item.bytes {
        return Err(fail(
            "stale_hash",
            format!("{} changed", item.path.display()),
            5,
        ));
    }
    let mut file = file.take(maximum + 1);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        let count = file.read(&mut buffer).map_err(io)?;
        if count == 0 {
            break;
        }
        budget.charge(0, count as u64)?;
        bytes += count as u64;
        if bytes > maximum {
            return Err(fail(
                "resource_budget",
                "Member grew past read allowance.",
                1,
            ));
        }
        hasher.update(&buffer[..count]);
    }
    if bytes != item.bytes || evidence::hex_lower(&hasher.finalize()) != item.sha256 {
        return Err(fail(
            "stale_hash",
            format!("{} changed", item.path.display()),
            5,
        ));
    }
    Ok(())
}

// Use the original logical source name, not the extensionless archive blob.
// Inventory hashing never parses a mesh as a document; actual document readers
// still enforce their own bound during the archived-source semantic replay.
fn source_read_limit(identity: &Path, limits: &d::Limits) -> u64 {
    match identity
        .extension()
        .and_then(|v| v.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json" | "toml" | "md" | "markdown") => limits.max_document_bytes,
        _ => limits.max_input_bytes,
    }
}
/// Read after relocation without reopening original absolute paths. The caller
/// supplies the previously selected manifest hash, not a freshly trusted rehash.
/// Every source and final product is then regenerated through production
/// libraries under the scoped archive resolver, including scheduler/lowering.
pub fn read_package(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
) -> Result<ReopenedNative> {
    read_package_with_resources(
        directory,
        expected_sha256,
        limits,
        &ReaderResources::default(),
    )
}

/// Caller-selected reader ceilings cannot be supplied or raised by the package.
/// The exact frozen declaration is retained; declarations above either ceiling
/// are refused before replay or loading the stored execution products.
pub fn read_package_with_resources(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
) -> Result<ReopenedNative> {
    read_package_with_resources_checked(directory, expected_sha256, limits, resources, |_| Ok(()))
}

/// Inspect the exact hash-bound original declaration before inventory loading or
/// semantic replay. Additional caller admission may only refuse; it cannot
/// alter the declaration or increase either reader ceiling. This callback is
/// NOT package validation: the full replay below remains mandatory on success.
pub fn read_package_with_resources_checked(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
    admit: impl FnOnce(&m::ResourceBudget) -> Result<()>,
) -> Result<ReopenedNative> {
    replay_package(directory, expected_sha256, limits, resources, admit, Ok)
}

/// Reopen and evaluate while independent downstream validators still resolve
/// every original source exclusively through this archive. The callback borrows
/// immutable replayed products; it receives no trusted/verified bypass. Normal
/// physics/source validation remains mandatory inside the callback. The resolver
/// is removed on every return/unwind, and the original replay deadline still
/// bounds this whole synchronous operation. Retained reports may escape it.
pub fn with_replayed_package<T>(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
    evaluate: impl FnOnce(&ReopenedNative) -> Result<T>,
) -> Result<T> {
    replay_package(
        directory,
        expected_sha256,
        limits,
        resources,
        |_| Ok(()),
        |package| evaluate(&package),
    )
}

/// A sealed package after the manifest, every member and every archived
/// source have been verified by size and SHA-256 against the manifest the
/// caller selected by hash, and the archived execution, sidecar, audit,
/// policy and bridge request have been loaded and cross-checked. Nothing has
/// been regenerated: both the hash-only verification (`verify_package`) and
/// the opt-in semantic replay (`read_package`) start from this state.
struct OpenedPackage {
    base: PathBuf,
    admission: ReadAdmission,
    budget: p::WorkBudget,
    manifest: Manifest,
    frozen: d::NativeManufacturingSource,
    execution: l::ExecutionPlan,
    sidecar: l::Sidecar,
    audit: l::AuditReport,
    policy: NativePolicy,
    bridge_request: Option<NativeBridgeRequest>,
    bridge_requested: bool,
    target_sha256: Option<String>,
    mapping: BTreeMap<PathBuf, super::resolver::ReadBinding>,
}

fn open_package(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
    admit: impl FnOnce(&m::ResourceBudget) -> Result<()>,
) -> Result<OpenedPackage> {
    let mut admission = ReadAdmission::new(resources)?;
    admission.validate_limits(limits)?;
    let base = directory.canonicalize().map_err(io)?;
    let manifest_path = base.join("native-package.json");
    let (manifest_probe, manifest_stamp): (ManifestProbe, _) = admission.probe(
        &manifest_path,
        limits.max_document_bytes,
        "invalid_package",
        Some(expected_sha256),
    )?;
    // Reject schema/kind mismatches before trusting even the frozen member edge.
    if !matches!(
        (
            manifest_probe.schema.as_str(),
            manifest_probe.plate.is_some()
        ),
        ("3dp/native-route-package/1", false) | ("3dp/native-route-package/2", true)
    ) || manifest_probe.route != "fslicer"
    {
        return Err(fail(
            "unsupported_package",
            "Use the explicit native route package reader",
            2,
        ));
    }
    let frozen_member = manifest_probe
        .members
        .0
        .as_ref()
        .ok_or_else(|| fail("missing_member", "frozen-plan.json", 5))?;
    if frozen_member.sha256 != manifest_probe.frozen_plan_sha256 {
        return Err(fail(
            "package_binding",
            "Original frozen-plan bytes differ.",
            5,
        ));
    }
    let frozen_path = local_path(&base, frozen_member)?;
    let probe = admission.resources(
        &frozen_path,
        limits,
        "invalid_package",
        Some(&frozen_member.sha256),
    )?;
    if probe.stamp.bytes != frozen_member.bytes {
        return Err(fail("stale_hash", "Original frozen-plan length changed", 5));
    }
    admit(&probe.declared)?;
    let mut budget = admission.budget(&probe.declared)?;
    let original_document_cap = limits
        .max_document_bytes
        .min(probe.declared.max_input_bytes)
        .min(probe.declared.memory_bytes);
    // The manifest is a generated product, bounded by the caller's document
    // cap and operation memory. Only the frozen original uses its input cap.
    let (manifest, _): (Manifest, _) = admission.typed(
        &manifest_path,
        limits.max_document_bytes,
        Some(&manifest_stamp),
        &mut budget,
        "invalid_package",
    )?;
    if !matches!(
        (manifest.schema.as_str(), manifest.plate.is_some()),
        ("3dp/native-route-package/1", false) | ("3dp/native-route-package/2", true)
    ) || manifest.route != "fslicer"
    {
        return Err(fail(
            "unsupported_package",
            "Use the explicit native route package reader; donor/imported G-code packages keep their own adapters.",
            2,
        ));
    }
    if manifest.members.len() > limits.max_events || manifest.sources.len() > limits.max_features {
        return Err(fail(
            "resource_budget",
            "Package inventory exceeds caller limits.",
            1,
        ));
    }
    let required = |name: &str| {
        manifest
            .members
            .get(name)
            .ok_or_else(|| fail("missing_member", name, 5))
    };
    for name in [
        "frozen-plan.json",
        "policy.json",
        "intent.json",
        "foundation.json",
        "schedule.json",
        "execution.json",
        "native.gcode",
        "subspans.json",
        "audit.json",
        "gates.json",
    ] {
        required(name)?;
    }
    let bridge_requested = match (
        &manifest.plate,
        &manifest.bridge_request_sha256,
        manifest.members.get("bridge-request.json"),
    ) {
        (None, Some(sha), Some(item)) if &item.sha256 == sha => true,
        (None, None, None) | (Some(_), None, None) => false,
        _ => {
            return Err(fail(
                "package_binding",
                "Bridge request must be a hashed member of one single-source package",
                5,
            ));
        }
    };
    if bridge_requested {
        for name in [
            "bridge-prior-intent.json",
            "bridge-prior-foundation.json",
            "bridge.json",
            "bridge-wall-partition.json",
        ] {
            required(name)?;
        }
        let policy_bytes = required("policy.json")?.bytes;
        let bridge_bytes = required("bridge-request.json")?.bytes;
        let original_bytes = probe
            .stamp
            .bytes
            .checked_add(policy_bytes)
            .and_then(|bytes| bytes.checked_add(bridge_bytes))
            .ok_or_else(|| fail("resource_budget", "Original bridge input size overflow", 1))?;
        if original_bytes > probe.declared.max_input_bytes.min(limits.max_input_bytes) {
            return Err(fail(
                "resource_budget",
                "Frozen plan, policy and bridge request exceed original or caller input allowance",
                1,
            ));
        }
    }
    if required("frozen-plan.json")?.sha256 != manifest.frozen_plan_sha256 {
        return Err(fail(
            "package_binding",
            "Original frozen-plan bytes differ.",
            5,
        ));
    }
    let (frozen, _): (d::NativeManufacturingSource, _) = admission.typed(
        &frozen_path,
        original_document_cap,
        Some(&probe.stamp),
        &mut budget,
        "invalid_package",
    )?;
    if frozen.resources() != &probe.declared {
        return Err(fail(
            "stale_hash",
            "Original resource declaration changed after probe",
            5,
        ));
    }
    let (target_sha256, layout) = match (&frozen, &manifest.plate) {
        (d::NativeManufacturingSource::Single(single), None) => {
            for name in ["sections.json", "walls.json", "quality.json"] {
                required(name)?;
            }
            (
                Some(single.plan().target_sha256().to_owned()),
                single.request().source_binding().layout,
            )
        }
        (d::NativeManufacturingSource::Plate(plate), Some(binding)) => {
            if *binding != PlatePackageBinding::for_plate(plate, &binding.owner_instance)? {
                return Err(fail(
                    "package_binding",
                    "Original child caps, targets, assembly bindings or owner differ",
                    5,
                ));
            }
            for source in plate.request().sources.values() {
                resources.admit(&source.frozen.request().declaration().resources)?;
            }
            for id in binding.targets.keys() {
                let prefix = format!("instance-{}", evidence::digest_bytes(id.as_bytes()));
                for name in ["sections.json", "walls.json", "quality.json"] {
                    required(&format!("{prefix}/{name}"))?;
                }
            }
            (
                None,
                plate_owner(plate, &binding.owner_instance)?
                    .request()
                    .source_binding()
                    .layout,
            )
        }
        _ => {
            return Err(fail(
                "package_binding",
                "Package kind and original manufacturing source differ",
                5,
            ));
        }
    };
    if layout != manifest.workspace_layout {
        return Err(fail("package_binding", "Attempt owner layout differs", 5));
    }
    let declared = frozen.resources();
    resources.admit(declared)?;
    admission.checkpoint()?;
    budget.charge(64 * 1024, 0)?;
    for (name, item) in &manifest.members {
        admission.checkpoint()?;
        if manifest.plate.is_some() && item.path != Path::new(name) {
            return Err(fail(
                "package_binding",
                "Stage key and relative member path differ",
                5,
            ));
        }
        let maximum = if name == "native.gcode" {
            limits.max_input_bytes
        } else {
            limits.max_document_bytes
        };
        verify_member(&base, item, maximum, &mut budget)?;
    }
    let mut source_bytes = 0u64;
    for (identity, item) in &manifest.sources {
        admission.checkpoint()?;
        source_bytes = source_bytes
            .checked_add(item.bytes)
            .ok_or_else(|| fail("resource_budget", "Source inventory size overflow.", 1))?;
        if source_bytes > declared.max_input_bytes.min(limits.max_input_bytes) {
            return Err(fail(
                "resource_budget",
                "Source inventory exceeds the original or reader total input allowance.",
                1,
            ));
        }
        verify_member(
            &base,
            item,
            source_read_limit(identity, limits),
            &mut budget,
        )?;
    }
    let execution: l::ExecutionPlan = admission.member(
        &base,
        required("execution.json")?,
        limits.max_document_bytes,
        &mut budget,
        "invalid_package",
    )?;
    let sidecar: l::Sidecar = admission.member(
        &base,
        required("subspans.json")?,
        limits.max_document_bytes,
        &mut budget,
        "invalid_package",
    )?;
    let audit: l::AuditReport = admission.member(
        &base,
        required("audit.json")?,
        limits.max_document_bytes,
        &mut budget,
        "invalid_package",
    )?;
    if execution.content_hash()? != execution.sha256
        || sidecar.content_hash()? != sidecar.sha256
        || sidecar.execution_sha256 != execution.sha256
        || audit.execution_sha256 != execution.sha256
        || audit.sidecar_sha256 != sidecar.sha256
        || sidecar.gcode_sha256 != required("native.gcode")?.sha256
        || audit.gcode_sha256 != sidecar.gcode_sha256
    {
        return Err(fail(
            "package_binding",
            "Native execution/final bytes/sidecar/audit identities disagree.",
            5,
        ));
    }
    let d::ScheduleSource::Native { intent } = &execution.schedule.source else {
        return Err(fail(
            "not_native_intent",
            "An imported schedule cannot claim a native route package.",
            5,
        ));
    };
    if intent.manufacturing.request_sha256() != manifest.request_sha256
        || intent.manufacturing.candidate_sha256() != manifest.candidate_sha256
    {
        return Err(fail(
            "package_binding",
            "Source/layout identity differs from native package.",
            5,
        ));
    }
    if frozen != intent.manufacturing {
        return Err(fail(
            "package_binding",
            "Execution does not retain the exact frozen generating plan.",
            5,
        ));
    }
    let mut bound_sources = Vec::new();
    artifacts(&json!(frozen), &mut bound_sources)?;
    for source in bound_sources {
        if manifest
            .aliases
            .get(&source.path)
            .and_then(|canonical| manifest.sources.get(canonical))
            .is_none_or(|a| a.sha256 != source.sha256)
        {
            return Err(fail(
                "missing_source",
                format!("Missing exact source {}", source.path.display()),
                5,
            ));
        }
    }
    let policy: NativePolicy = admission.member(
        &base,
        required("policy.json")?,
        limits.max_document_bytes,
        &mut budget,
        "invalid_policy",
    )?;
    let bridge_request: Option<NativeBridgeRequest> = if bridge_requested {
        Some(admission.member(
            &base,
            required("bridge-request.json")?,
            limits.max_document_bytes,
            &mut budget,
            "invalid_bridge_request",
        )?)
    } else {
        None
    };
    let mut mapping = BTreeMap::new();
    for (alias, canonical) in &manifest.aliases {
        if !alias.is_absolute() || super::resolver::normalized(alias).map_err(io)? != *alias {
            return Err(fail(
                "source_alias_changed",
                "Archive aliases must be absolute lexical identities",
                5,
            ));
        }
        let member = manifest
            .sources
            .get(canonical)
            .ok_or_else(|| fail("missing_source", "Alias target is absent", 5))?;
        mapping.insert(
            alias.clone(),
            super::resolver::ReadBinding {
                identity: canonical.clone(),
                physical: base.join(&member.path),
            },
        );
    }
    admission.checkpoint()?;
    Ok(OpenedPackage {
        base,
        admission,
        budget,
        manifest,
        frozen,
        execution,
        sidecar,
        audit,
        policy,
        bridge_request,
        bridge_requested,
        target_sha256,
        mapping,
    })
}

/// Opt-in semantic replay (the `native-package` verb and the optimisation
/// and capture readers): regenerate every stage from the archived sources
/// and compare with the sealed products byte for byte.
fn replay_package<T>(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
    admit: impl FnOnce(&m::ResourceBudget) -> Result<()>,
    evaluate: impl FnOnce(ReopenedNative) -> Result<T>,
) -> Result<T> {
    let OpenedPackage {
        base,
        mut admission,
        mut budget,
        manifest,
        frozen,
        execution,
        sidecar,
        audit,
        policy,
        bridge_request,
        bridge_requested,
        target_sha256,
        mapping,
    } = open_package(directory, expected_sha256, limits, resources, admit)?;
    if manifest.implementation_sha256 != implementation_identity() {
        return Err(fail(
            "implementation_changed",
            "Replay needs the native route implementation of the same crate version.",
            5,
        ));
    }
    let required = |name: &str| {
        manifest
            .members
            .get(name)
            .ok_or_else(|| fail("missing_member", name, 5))
    };
    // All production source reads in this call resolve only through the checked
    // archive. Original identities are retained; no fallback or source rewrite.
    let saved_schedule: crate::native_schedule::ScheduleOutcome = admission.member(
        &base,
        required("schedule.json")?,
        limits.max_document_bytes,
        &mut budget,
        "invalid_package",
    )?;
    admission.checkpoint()?;
    let mut replayed = BTreeSet::new();
    super::resolver::with_sources(mapping, || -> Result<T> {
        if let d::NativeManufacturingSource::Plate(plate) = &frozen {
            let graph = source_graph(
                None,
                &plate
                    .request()
                    .sources
                    .values()
                    .map(|s| &s.frozen)
                    .collect::<Vec<_>>(),
                frozen.resources().max_input_bytes.min(limits.max_input_bytes),
                limits.max_document_bytes,
                &mut budget,
            )?;
            if graph != json!({"sources":manifest.sources,"aliases":manifest.aliases}) {
                return Err(fail(
                    "package_binding",
                    "Archived closure differs from every original child source graph",
                    5,
                ));
            }
            // This inventory is evidence too, rather than an unchecked side file.
            if admission.member::<Value>(&base, required("source-index.json")?, limits.max_document_bytes,
                &mut budget, "invalid_package")? != graph
            {
                return Err(fail(
                    "package_binding",
                    "Source index differs from reconstructed archive",
                    5,
                ));
            }
        }
        let mut retain = |name: &str, value: &[u8]| {
            admission.checkpoint()?;
            let old = required(name)?;
            if old.bytes != value.len() as u64 || old.sha256 != evidence::digest_bytes(value) {
                return Err(fail(
                    "native_replay_mismatch",
                    format!("Replayed {name} differs from preserved product"),
                    5,
                ));
            }
            replayed.insert(name.to_owned());
            Ok(())
        };
        let regenerated = match &frozen {
            d::NativeManufacturingSource::Single(single) => {
                single.verify()?;
                let result = if let Some(request) = bridge_request.as_ref() {
                    super::compose::compose_bridge_replay(
                        single,
                        &policy,
                        request,
                        &execution.machine,
                        &mut budget,
                        Some(&saved_schedule),
                        &mut retain,
                    )?
                } else {
                    super::compose::compose_replay(
                        single,
                        &policy,
                        &execution.machine,
                        &mut budget,
                        Some(&saved_schedule),
                        &mut retain,
                    )?
                };
                NativeExecution {
                    intent: result.intent,
                    foundation: result.foundation,
                    scheduled: result.scheduled,
                    execution: result.execution,
                    output: result.output,
                    audit: result.audit,
                    gates: result.gates,
                }
            }
            d::NativeManufacturingSource::Plate(plate) => {
                super::compose::compose_plate_replay(plate, &policy, &execution.machine,
                    &mut budget, Some(&saved_schedule), &mut retain)?.route
            }
        };
        drop(retain);
        if bridge_requested
            && [
                "bridge-prior-intent.json",
                "bridge-prior-foundation.json",
                "bridge.json",
                "bridge-wall-partition.json",
                "quality.json",
                "intent.json",
                "execution.json",
                "audit.json",
            ]
            .iter()
            .any(|name| !replayed.contains(*name))
        {
            return Err(fail(
                "native_replay_mismatch",
                "Bridge, purpose, quality or process product was not regenerated",
                5,
            ));
        }
        if manifest.plate.is_some()
            && manifest
                .members
                .keys()
                .any(|name| name.starts_with("instance-") && !replayed.contains(name))
        {
            return Err(fail(
                "native_replay_mismatch",
                "Unreplayed plate instance product in inventory",
                5,
            ));
        }
        if regenerated.execution != execution
            || regenerated.output.sidecar != sidecar
            || regenerated.audit != audit
            || regenerated.gates != manifest.gates
            || !manifest.pipeline_completed
            || manifest.selection_eligible != regenerated.gates.is_empty()
            || crate::evidence::digest_bytes(regenerated.output.gcode.as_bytes())
                != required("native.gcode")?.sha256
        {
            return Err(fail(
                "native_replay_mismatch",
                "Stored completion, gates or final bytes differ from archived-source semantic replay.",
                5,
            ));
        }
        let inspection = PackageInspection {
            route: "fslicer",
            package_sha256: expected_sha256.into(),
            request_sha256: frozen.request_sha256().into(),
            candidate_sha256: frozen.candidate_sha256().into(),
            target_sha256,
            plate: manifest.plate.clone(),
            bridge_request_sha256: manifest.bridge_request_sha256.clone(),
            byte_integrity_verified: true,
            members_checked: manifest.members.len(),
            source_files_checked: manifest.sources.len(),
            pipeline_completed: manifest.pipeline_completed,
            selection_eligible: manifest.selection_eligible,
            semantic_replay_verified: true,
            byte_audit_verified: true,
            gates: manifest.gates.clone(),
            gcode_sha256: sidecar.gcode_sha256.clone(),
            workspace_layout: manifest.workspace_layout,
        };
        let package = ReopenedNative {
            inspection,
            execution,
            output: regenerated.output,
            audit,
            policy,
            bridge_request,
        };
        admission.checkpoint()?;
        budget.checkpoint()?;
        let evaluated = evaluate(package);
        admission.checkpoint()?;
        budget.checkpoint()?;
        evaluated
    })
    .map_err(io)?
}

/// Hash-only verification plus the FS03 byte audit re-run on the archived
/// final bytes. Every member and archived source is checked by size and
/// SHA-256 against the manifest the caller selected by hash; execution.json,
/// subspans.json and audit.json are cross-checked; then `lowering::audit`
/// re-reads native.gcode against execution.json and must reproduce the sealed
/// audit.json exactly. No stage is regenerated. This is what readiness and
/// the print gate run on every read; `read_package` is the opt-in replay.
pub fn verify_package(
    directory: &Path,
    expected_sha256: &str,
    limits: &d::Limits,
    resources: &ReaderResources,
) -> Result<PackageInspection> {
    let OpenedPackage {
        base,
        admission,
        budget: _,
        manifest,
        frozen,
        execution,
        sidecar,
        audit,
        target_sha256,
        mapping,
        ..
    } = open_package(directory, expected_sha256, limits, resources, |_| Ok(()))?;
    let gcode_member = manifest
        .members
        .get("native.gcode")
        .ok_or_else(|| fail("missing_member", "native.gcode", 5))?;
    let gcode = read(&local_path(&base, gcode_member)?, limits.max_input_bytes)?;
    if evidence::digest_bytes(&gcode) != gcode_member.sha256 {
        return Err(fail("stale_hash", "native.gcode changed", 5));
    }
    admission.checkpoint()?;
    let reopened = super::resolver::with_sources(mapping, || -> Result<l::AuditReport> {
        Ok(l::audit(&execution, &gcode, &sidecar, limits)?)
    })
    .map_err(io)??;
    admission.checkpoint()?;
    if reopened != audit {
        return Err(fail(
            "audit_mismatch",
            "FS03 byte audit of the archived final bytes differs from the sealed audit.json.",
            5,
        ));
    }
    Ok(PackageInspection {
        route: "fslicer",
        package_sha256: expected_sha256.into(),
        request_sha256: frozen.request_sha256().into(),
        candidate_sha256: frozen.candidate_sha256().into(),
        target_sha256,
        plate: manifest.plate.clone(),
        bridge_request_sha256: manifest.bridge_request_sha256.clone(),
        byte_integrity_verified: true,
        members_checked: manifest.members.len(),
        source_files_checked: manifest.sources.len(),
        pipeline_completed: manifest.pipeline_completed,
        selection_eligible: manifest.selection_eligible,
        semantic_replay_verified: false,
        byte_audit_verified: true,
        gates: manifest.gates.clone(),
        gcode_sha256: sidecar.gcode_sha256.clone(),
        workspace_layout: manifest.workspace_layout,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_ceiling_is_independent_of_package_declaration() {
        let ceiling = ReaderResources::default();
        let mut original = m::ResourceBudget {
            memory_bytes: ceiling.memory_bytes,
            wall_time_seconds: ceiling.wall_time_seconds,
            max_candidates: 1,
            max_input_bytes: 1024,
        };
        ceiling.admit(&original).unwrap();
        original.memory_bytes += 1;
        assert_eq!(
            ceiling.admit(&original).unwrap_err().code,
            "resource_budget"
        );
        ReaderResources {
            memory_bytes: original.memory_bytes,
            ..ceiling.clone()
        }
        .admit(&original)
        .unwrap();
        original.memory_bytes = ceiling.memory_bytes;
        original.wall_time_seconds += 1;
        assert_eq!(
            ceiling.admit(&original).unwrap_err().code,
            "resource_budget"
        );
        ReaderResources {
            wall_time_seconds: original.wall_time_seconds,
            ..ceiling.clone()
        }
        .admit(&original)
        .unwrap();
        assert_eq!(
            ReaderResources {
                memory_bytes: 0,
                ..ceiling
            }
            .admit(&original)
            .unwrap_err()
            .code,
            "invalid_budget"
        );
    }

    #[test]
    fn streamed_real_stl_and_3mf_inventory_use_input_bound_documents_keep_document_bound() {
        for (name, bytes) in [
            (
                "opening.stl",
                &include_bytes!("../../manufacturing/example/cad/opening.stl")[..],
            ),
            (
                "concave.3mf",
                &include_bytes!("../../../tests/fixtures/fslicer_walls_reference/concave.3mf")[..],
            ),
        ] {
            let base =
                std::env::temp_dir().join(format!("fs08-source-bound-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&base).unwrap();
            fs::write(base.join("blob"), bytes).unwrap();
            let item = Member {
                path: "blob".into(),
                sha256: evidence::digest_bytes(bytes),
                bytes: bytes.len() as u64,
            };
            let mut limits = d::Limits::default();
            limits.max_input_bytes = item.bytes;
            limits.max_document_bytes = item.bytes - 1;
            let mut budget = p::WorkBudget::new(&m::ResourceBudget {
                memory_bytes: 1024 * 1024,
                wall_time_seconds: 60,
                max_candidates: 1,
                max_input_bytes: item.bytes,
            })
            .unwrap();
            verify_member(
                &base,
                &item,
                source_read_limit(Path::new(name), &limits),
                &mut budget,
            )
            .unwrap();
            for document in ["source.json", "source.TOML", "brief.md", "brief.markdown"] {
                assert_eq!(
                    verify_member(
                        &base,
                        &item,
                        source_read_limit(Path::new(document), &limits),
                        &mut budget
                    )
                    .unwrap_err()
                    .code,
                    "resource_budget"
                );
            }
            limits.max_input_bytes -= 1;
            assert_eq!(
                verify_member(
                    &base,
                    &item,
                    source_read_limit(Path::new(name), &limits),
                    &mut budget
                )
                .unwrap_err()
                .code,
                "resource_budget"
            );
            fs::remove_dir_all(&base).unwrap();
        }
    }
    struct AdmissionDocument(PathBuf);
    impl AdmissionDocument {
        fn new(value: &Value) -> Self {
            let path = std::env::temp_dir()
                .join(format!("native-admission-{}.json", uuid::Uuid::new_v4()));
            fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
            Self(path)
        }
        fn bytes(&self) -> Vec<u8> {
            fs::read(&self.0).unwrap()
        }
    }
    impl Drop for AdmissionDocument {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    fn admission_caps() -> m::ResourceBudget {
        m::ResourceBudget {
            memory_bytes: 64 * 1024 * 1024,
            wall_time_seconds: 120,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        }
    }
    fn admission_error<T>(result: Result<T>, code: &str, exit: i32) -> NativeFailure {
        let error = result.err().expect("admission must refuse");
        assert_eq!(
            (error.code.as_str(), error.exit_code),
            (code, exit),
            "{error}"
        );
        error
    }

    #[test]
    fn alias_request_and_child_reads_share_original_input_memory_and_deadline() {
        let root = admission_caps();
        let mut child = root.clone();
        child.memory_bytes /= 2;
        child.max_input_bytes = 4096;
        child.wall_time_seconds = 60;
        let document =
            AdmissionDocument::new(&json!({"request":{"declaration":{"resources":child}}}));
        let expected = evidence::digest_bytes(&document.bytes());
        let request = AdmissionDocument::new(&json!({
            "schema":"3dp/native-plate-request/1", "resources":root,
            "sources":{"named-source":{"path":document.0,"sha256":expected}},
            "instances":[{"id":"complete-instance","source":"named-source"}]
        }));
        let limits = d::Limits::default();
        let reader = ReaderResources::default();
        // Model an operation already beyond the child's 60 s allowance but
        // inside the unchanged first request's 120 s allowance. No sleep or
        // increased declaration is needed to distinguish the two semantics.
        let started = std::time::Instant::now() - std::time::Duration::from_secs(75);
        let embedded = AdmissionDocument::new(&json!({"request":{
            "resources":root,
            "sources":{"named-source":{"frozen":serde_json::from_slice::<Value>(&document.bytes()).unwrap()}}
        }}));
        let mut embedded_admission = ReadAdmission::new(&reader).unwrap();
        embedded_admission.started = started;
        let embedded_probe = embedded_admission
            .resources(&embedded.0, &limits, "invalid_plan", None)
            .unwrap();
        assert_eq!(embedded_probe.declared, root);
        let mut embedded_budget = embedded_admission.budget(&embedded_probe.declared).unwrap();
        let (_, embedded_bytes): (Value, _) = embedded_admission
            .typed(
                &embedded.0,
                embedded_probe.maximum,
                Some(&embedded_probe.stamp),
                &mut embedded_budget,
                "invalid_plan",
            )
            .unwrap();
        assert_eq!(embedded_bytes, embedded.bytes());
        let deadline = started + std::time::Duration::from_secs(root.wall_time_seconds);
        assert_eq!(embedded_admission.started, started);
        assert_eq!(embedded_budget.backend_allowance().1, deadline);
        let mut admission = ReadAdmission::new(&reader).unwrap();
        admission.started = started;
        let probe = admission
            .request_resources(&request.0, &limits, "invalid_plan")
            .unwrap();
        assert_eq!(probe.declared, root);
        assert_eq!(probe.stamp.bytes(), request.bytes().len() as u64);
        assert_eq!(
            probe.stamp.sha256(),
            evidence::digest_bytes(&request.bytes())
        );
        let mut budget = admission.budget(&probe.declared).unwrap();
        assert_eq!(
            budget.backend_allowance().1,
            admission.started + std::time::Duration::from_secs(120)
        );
        let (parsed, bytes): (Value, _) = admission
            .typed_probed(&request.0, &probe, None, &mut budget, "invalid_plan")
            .unwrap();
        assert_eq!(bytes, request.bytes());
        assert_eq!(parsed["sources"]["named-source"]["sha256"], expected);
        for reads in 1..=2u64 {
            let probe = admission
                .resources(&document.0, &limits, "invalid_plan", Some(&expected))
                .unwrap();
            assert!(!probe.is_plate);
            assert_eq!(probe.declared, child);
            let (_, bytes): (Value, _) = admission
                .typed_probed(
                    &document.0,
                    &probe,
                    Some(&expected),
                    &mut budget,
                    "invalid_plan",
                )
                .unwrap();
            assert_eq!(bytes, document.bytes());
            assert_eq!(
                admission.remaining_input_bytes().unwrap(),
                root.max_input_bytes - request.bytes().len() as u64 - reads * bytes.len() as u64
            );
            assert!(admission.remaining_input_bytes().unwrap() > child.max_input_bytes);
            assert_eq!(
                budget.backend_allowance().1,
                embedded_budget.backend_allowance().1
            );
            assert_eq!(admission.started, started);
            assert_eq!(budget.backend_allowance().1, deadline);
            assert!(started.elapsed() > std::time::Duration::from_secs(child.wall_time_seconds));
            admission.checkpoint().unwrap();
            budget.checkpoint().unwrap();
            embedded_admission.checkpoint().unwrap();
            embedded_budget.checkpoint().unwrap();
        }
        admission_error(admission.budget(&root), "invalid_budget", 2);
        // A caller input ceiling is cumulative, even though each document and
        // the child declaration individually fit it. No per-alias reset.
        let mut smaller = limits.clone();
        smaller.max_input_bytes = (request.bytes().len() + document.bytes().len() - 1) as u64;
        let mut admission = ReadAdmission::new(&reader).unwrap();
        let probe = admission
            .request_resources(&request.0, &smaller, "invalid_plan")
            .unwrap();
        let mut budget = admission.budget(&probe.declared).unwrap();
        admission
            .typed_probed::<Value>(&request.0, &probe, None, &mut budget, "invalid_plan")
            .unwrap();
        let probe = admission
            .resources(&document.0, &smaller, "invalid_plan", Some(&expected))
            .unwrap();
        let error = admission_error(
            admission.typed_probed::<Value>(
                &document.0,
                &probe,
                Some(&expected),
                &mut budget,
                "invalid_plan",
            ),
            "resource_budget",
            1,
        );
        assert!(error.message.contains("aggregate input"));
    }

    #[test]
    fn original_child_parser_is_reserved_before_deserialize_and_stamp_races_refuse() {
        let root = admission_caps();
        let request = AdmissionDocument::new(&json!({"resources":root}));
        let reader = ReaderResources::default();
        let limits = d::Limits::default();
        let mut admission = ReadAdmission::new(&reader).unwrap();
        let probe = admission
            .request_resources(&request.0, &limits, "invalid_plan")
            .unwrap();
        let mut budget = admission.budget(&probe.declared).unwrap();
        admission
            .typed_probed::<Value>(&request.0, &probe, None, &mut budget, "invalid_plan")
            .unwrap();
        let mut child = root.clone();
        child.memory_bytes = 2 * 1024 * 1024;
        let document =
            AdmissionDocument::new(&json!({"request":{"declaration":{"resources":child}},
            "ignored_payload":"x".repeat(256 * 1024)}));
        let sha = evidence::digest_bytes(&document.bytes());
        let probe = admission
            .resources(&document.0, &limits, "invalid_plan", Some(&sha))
            .unwrap();
        // ResourceFields would fail typed parsing (no top-level resources).
        // The specific parser reservation refusal must happen first.
        let error = admission_error(
            admission.typed_probed::<ResourceFields>(
                &document.0,
                &probe,
                Some(&sha),
                &mut budget,
                "invalid_plan",
            ),
            "resource_budget",
            1,
        );
        assert!(
            error
                .message
                .contains("Original child cannot admit parser reservation")
        );
        // A forged Artifact is refused during streaming BEFORE its tiny input
        // declaration could mask the stale-byte error with resource_budget.
        let mut changed: Value = serde_json::from_slice(&document.bytes()).unwrap();
        changed["request"]["declaration"]["resources"]["max_input_bytes"] = json!(1);
        fs::write(&document.0, serde_json::to_vec(&changed).unwrap()).unwrap();
        admission_error(
            admission.resources(&document.0, &limits, "invalid_plan", Some(&sha)),
            "stale_hash",
            5,
        );

        let changed_sha = evidence::digest_bytes(&document.bytes());
        let error = admission_error(
            admission.resources(&document.0, &limits, "invalid_plan", Some(&changed_sha)),
            "resource_budget",
            1,
        );
        assert!(error.message.contains("original input/memory"));

        let document = AdmissionDocument::new(&json!({"resources":root,"v":1}));
        let mut admission = ReadAdmission::new(&reader).unwrap();
        let probe = admission
            .request_resources(&document.0, &limits, "invalid_plan")
            .unwrap();
        let mut budget = admission.budget(&probe.declared).unwrap();
        let old = document.bytes();
        let changed = String::from_utf8(old.clone())
            .unwrap()
            .replace("\"v\":1", "\"v\":2");
        assert_ne!(old.as_slice(), changed.as_bytes());
        assert_eq!(old.len(), changed.len());
        fs::write(&document.0, changed.as_bytes()).unwrap();
        admission_error(
            admission.typed_probed::<Value>(&document.0, &probe, None, &mut budget, "invalid_plan"),
            "stale_hash",
            5,
        );
        // The original proof also refuses a shorter document before parsing,
        // even when the new bytes are themselves malformed JSON.
        fs::write(&document.0, b"{").unwrap();
        assert!(document.bytes().len() < old.len());
        admission_error(
            admission.typed_probed::<Value>(&document.0, &probe, None, &mut budget, "invalid_plan"),
            "stale_hash",
            5,
        );
    }

    #[test]
    fn admission_checks_preprobe_deadline_and_later_geometry_deadline_without_sleep() {
        let root = admission_caps();
        let document = AdmissionDocument::new(&json!({"resources":root}));
        let reader = ReaderResources::default();
        let limits = d::Limits::default();
        let mut admission = ReadAdmission::new(&reader).unwrap();
        admission.started = std::time::Instant::now() - std::time::Duration::from_secs(121);
        let missing = document.0.with_extension("missing");
        admission_error(
            admission.request_resources(&missing, &limits, "invalid_plan"),
            "resource_budget",
            1,
        );
        // The source's earlier declaration is measured from the preprobe start,
        // not from discovery of that declaration or later WorkBudget creation.
        let mut admission = ReadAdmission::new(&reader).unwrap();
        admission.started = std::time::Instant::now() - std::time::Duration::from_secs(5);
        let probe = admission
            .request_resources(&document.0, &limits, "invalid_plan")
            .unwrap();
        let mut budget = admission.budget(&probe.declared).unwrap();
        assert_eq!(
            budget.backend_allowance().1,
            admission.started + std::time::Duration::from_secs(120)
        );
        budget.cancel();
        admission_error(
            admission.typed_probed::<Value>(&document.0, &probe, None, &mut budget, "invalid_plan"),
            "cancelled",
            130,
        );
        let mut invalid = limits;
        invalid.max_document_bytes = 0;
        let mut admission = ReadAdmission::new(&reader).unwrap();
        admission_error(
            admission.request_resources(&missing, &invalid, "invalid_plan"),
            "invalid_limits",
            2,
        );
    }

    #[test]
    fn first_probe_memory_refusal_precedes_malformed_json() {
        let document = AdmissionDocument::new(&json!({}));
        fs::write(&document.0, b"{\"resources\":").unwrap();
        let bytes = document.bytes();
        assert!(serde_json::from_slice::<Value>(&bytes).is_err());
        let limits = d::Limits::default();
        let mut tiny = ReadAdmission::new(&ReaderResources {
            memory_bytes: 1024,
            ..ReaderResources::default()
        })
        .unwrap();
        assert!(tiny.original_memory.is_none());
        let error = admission_error(
            tiny.request_resources(&document.0, &limits, "invalid_plan"),
            "resource_budget",
            1,
        );
        assert!(error.message.contains("parser reservation"));
        assert!(error.message.contains("before full read"));
        // With enough probe scratch the SAME bytes reach the syntax error.
        let mut ordinary = ReadAdmission::new(&ReaderResources::default()).unwrap();
        admission_error(
            ordinary.request_resources(&document.0, &limits, "invalid_plan"),
            "invalid_plan",
            2,
        );
        assert_eq!(document.bytes(), bytes);
    }
}
