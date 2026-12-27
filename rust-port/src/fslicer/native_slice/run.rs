use super::*;
use crate::evidence::{self, JobLock};
use serde_json::{Map, Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone)]
pub struct RunOptions {
    pub workspace: PathBuf,
    pub plan: PathBuf,
    pub policy: PathBuf,
    pub reference_gcode: PathBuf,
}
#[derive(Debug)]
pub struct RunOutcome {
    pub payload: Map<String, Value>,
    pub exit_code: i32,
}
fn workspace(frozen: &m::FrozenPlan) -> Result<PathBuf> {
    json!(frozen.request())["workspace"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| fail("workspace_mismatch", "Frozen request has no workspace", 2))
}
fn next_engineered(root: &Path) -> Result<PathBuf> {
    let parent = root.join("print");
    fs::create_dir_all(&parent).map_err(io)?;
    let mut largest = 0u32;
    for entry in fs::read_dir(&parent).map_err(io)? {
        let entry = entry.map_err(io)?;
        if entry.file_type().map_err(io)?.is_dir() {
            if let Some(value) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.split('-').next())
                .and_then(|s| s.parse::<u32>().ok())
            {
                largest = largest.max(value);
            }
        }
    }
    let next = largest
        .checked_add(1)
        .ok_or_else(|| fail("attempt_limit", "Attempt counter overflow", 5))?;
    let directory = parent.join(format!("{next:04}-slice-native"));
    fs::create_dir(&directory).map_err(io)?;
    Ok(directory)
}
/// Retention sink that writes each stage product once and records its size.
/// Sizes are reported in the attempt payload; there is no document allowance.
struct Retention<'a> {
    directory: &'a Path,
    bytes: Map<String, Value>,
}
impl Retention<'_> {
    fn new(directory: &Path) -> Retention<'_> {
        Retention {
            directory,
            bytes: Map::new(),
        }
    }
    fn write(&mut self, name: &str, value: &[u8]) -> Result<()> {
        let path = self.directory.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(io)?;
        }
        package::write(&path, value)?;
        self.bytes.insert(name.to_owned(), json!(value.len()));
        Ok(())
    }
}

fn execute(
    directory: &Path,
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    plan_bytes: &[u8],
    policy_bytes: &[u8],
    machine: &l::MachineProfile,
) -> Result<RunOutcome> {
    package::write(&directory.join("frozen-plan.json"), plan_bytes)?;
    package::write(&directory.join("policy.json"), policy_bytes)?;
    let resources = &frozen.request().declaration().resources;
    let sources = package::archive_sources(directory, frozen, resources.max_input_bytes)?;
    package::write_json(&directory.join("source-index.json"), &sources)?;
    let mut budget = p::WorkBudget::new(resources)?;
    let mut retention = Retention::new(directory);
    let prepared = compose(frozen, policy, machine, &mut budget, |name, value| {
        retention.write(name, value)
    })?;
    // Seal verifies the final file's exact bytes against the composed audit
    // and records every member by hash. The sealed package is not regenerated
    // here; the `native-package` verb is the opt-in semantic replay.
    let artifact = package::seal(directory, frozen, sources, &prepared, &policy.limits, None)?;
    let passed = prepared.gates.is_empty();
    let gates = prepared.gates.clone();
    drop(prepared);
    Ok(RunOutcome { payload: json!({"route":"fslicer","workspace_layout":frozen.request().source_binding().layout,
        "attempt":directory,"native_package":artifact,"pipeline_completed":true,"selection_eligible":passed,
        "gcode":evidence::artifact(&directory.join("native.gcode")).map_err(io)?,
        "request_sha256":frozen.request_sha256(),"candidate_sha256":frozen.candidate_sha256(),
        "gates":gates,"retained_bytes":retention.bytes,
        "reported_estimate_bytes":budget.reported_bytes(),
        "scope":"Native Rust sections/walls/fill/schedule/lowering; exact output is offline evidence. No printer dispatch or physical authorization."})
        .as_object().unwrap().clone(), exit_code: if passed {0} else {1} })
}

fn execute_bridge(
    directory: &Path,
    frozen: &m::FrozenPlan,
    policy: &NativePolicy,
    plan_bytes: &[u8],
    policy_bytes: &[u8],
    bridge_bytes: &[u8],
    bridge: &NativeBridgeRequest,
    machine: &l::MachineProfile,
    mut budget: p::WorkBudget,
) -> Result<RunOutcome> {
    package::write(&directory.join("frozen-plan.json"), plan_bytes)?;
    package::write(&directory.join("policy.json"), policy_bytes)?;
    package::write(&directory.join("bridge-request.json"), bridge_bytes)?;
    let resources = &frozen.request().declaration().resources;
    let sources = package::archive_sources(directory, frozen, resources.max_input_bytes)?;
    package::write_json(&directory.join("source-index.json"), &sources)?;
    let mut retention = Retention::new(directory);
    let prepared = compose_with_bridge(
        frozen,
        policy,
        bridge,
        machine,
        &mut budget,
        |name, bytes| retention.write(name, bytes),
    )?;
    let bridge_sha256 = evidence::digest_bytes(bridge_bytes);
    let artifact = package::seal(
        directory,
        frozen,
        sources,
        &prepared,
        &policy.limits,
        Some(&bridge_sha256),
    )?;
    let passed = prepared.gates.is_empty();
    let gates = prepared.gates.clone();
    drop(prepared);
    Ok(RunOutcome { payload: json!({"route":"fslicer","workspace_layout":frozen.request().source_binding().layout,
        "attempt":directory,"native_package":artifact,"pipeline_completed":true,"selection_eligible":passed,
        "bridge_request_sha256":bridge_sha256,
        "gcode":evidence::artifact(&directory.join("native.gcode")).map_err(io)?,
        "request_sha256":frozen.request_sha256(),"candidate_sha256":frozen.candidate_sha256(),
        "gates":gates,"retained_bytes":retention.bytes,
        "reported_estimate_bytes":budget.reported_bytes(),
        "scope":"Source-bound native bridge archive; the native-package verb is the opt-in cold replay. Physical, comparative and print gates remain. No printer dispatch."})
        .as_object().unwrap().clone(), exit_code: if passed {0} else {1} })
}

/// Library-only complete bridge publication. The caller supplies a file, not
/// an uncharged trusted request; all three original documents share the first
/// frozen plan's input, parser-memory and time declaration.
pub fn run_with_bridge(options: &RunOptions, bridge_path: &Path) -> Result<RunOutcome> {
    let reader = ReaderResources::default();
    let mut admission = package::ReadAdmission::new(&reader)?;
    let root = options.workspace.canonicalize().map_err(io)?;
    let limits = d::Limits::default();
    let probe = admission.resources(&options.plan, &limits, "invalid_plan", None)?;
    if probe.is_plate {
        return Err(fail(
            "invalid_plan",
            "Bridge request requires one frozen source",
            2,
        ));
    }
    let mut budget = admission.budget(&probe.declared)?;
    let (frozen, plan_bytes): (m::FrozenPlan, _) =
        admission.typed_probed(&options.plan, &probe, None, &mut budget, "invalid_plan")?;
    frozen.verify()?;
    admission.checkpoint()?;
    if workspace(&frozen)?.canonicalize().map_err(io)? != root {
        return Err(fail(
            "workspace_mismatch",
            "Plan belongs to a different workspace",
            2,
        ));
    }
    if frozen.request().source_binding().layout == m::WorkspaceKind::Scene {
        return Err(fail(
            "unsupported_native_layout",
            "Scene bridge archive is not supported",
            1,
        ));
    }
    let (policy, policy_bytes): (NativePolicy, _) = admission.typed_input(
        &options.policy,
        limits
            .max_document_bytes
            .min(probe.declared.max_input_bytes),
        &mut budget,
        "invalid_policy",
    )?;
    policy.validate()?;
    admission.validate_limits(&policy.limits)?;
    let (bridge, bridge_bytes): (NativeBridgeRequest, _) = admission.typed_input(
        bridge_path,
        policy
            .limits
            .max_document_bytes
            .min(probe.declared.max_input_bytes),
        &mut budget,
        "invalid_bridge_request",
    )?;
    let machine = l::MachineProfile::captured_q2(
        &options.reference_gcode,
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &policy.limits,
    )?;
    admission.checkpoint()?;
    let parameters = json!({"route":"fslicer","plan_sha256":evidence::digest_bytes(&plan_bytes),
        "policy_sha256":evidence::digest_bytes(&policy_bytes),
        "bridge_request_sha256":evidence::digest_bytes(&bridge_bytes),
        "reference_sha256":machine.reference_sha256,
        "implementation_sha256":implementation_identity()});
    publish(
        &root,
        frozen.request().source_binding().layout,
        parameters,
        |directory| {
            admission.checkpoint()?;
            execute_bridge(
                directory,
                &frozen,
                &policy,
                &plan_bytes,
                &policy_bytes,
                &bridge_bytes,
                &bridge,
                &machine,
                budget,
            )
        },
    )
}
pub fn run(options: &RunOptions) -> Result<RunOutcome> {
    let root = options.workspace.canonicalize().map_err(io)?;
    let frozen = m::FrozenPlan::read(&options.plan)?;
    if workspace(&frozen)?.canonicalize().map_err(io)? != root {
        return Err(fail(
            "workspace_mismatch",
            "Plan belongs to a different existing workspace.",
            2,
        ));
    }
    if frozen.request().source_binding().layout == m::WorkspaceKind::Scene {
        return Err(fail(
            "unsupported_native_layout",
            "Native route currently supports engineered and artwork sources; scene history replay needs its own directory inventory.",
            1,
        ));
    }
    let plan_bytes = package::read(
        &options.plan,
        frozen.request().declaration().resources.max_input_bytes,
    )?;
    // Protect a read/verify race: the retained exact JSON must describe the plan
    // that was independently verified, without normalizing its original bytes.
    let retained: m::FrozenPlan =
        serde_json::from_slice(&plan_bytes).map_err(|e| fail("invalid_plan", e.to_string(), 2))?;
    if retained != frozen {
        return Err(fail("stale_hash", "Frozen plan changed during read.", 5));
    }
    let policy_bytes = package::read(
        &options.policy,
        frozen.request().declaration().resources.max_input_bytes,
    )?;
    let policy: NativePolicy = serde_json::from_slice(&policy_bytes)
        .map_err(|e| fail("invalid_policy", e.to_string(), 2))?;
    policy.validate()?;
    let machine = l::MachineProfile::captured_q2(
        &options.reference_gcode,
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        &policy.limits,
    )?;
    let parameters = json!({"route":"fslicer","plan_sha256":evidence::digest_bytes(&plan_bytes),
        "policy_sha256":evidence::digest_bytes(&policy_bytes),"reference_sha256":machine.reference_sha256,
        "implementation_sha256":implementation_identity()});
    publish(
        &root,
        frozen.request().source_binding().layout,
        parameters,
        |directory| {
            execute(
                directory,
                &frozen,
                &policy,
                &plan_bytes,
                &policy_bytes,
                &machine,
            )
        },
    )
}

/// Archive a complete frozen plate into one explicitly named original child's
/// workspace. All other workspaces and targets remain independent source
/// identities. Admission ceilings are caller inputs, never package authority.
pub fn run_plate(
    options: &RunOptions,
    owner_instance: &str,
    limits: &d::Limits,
    reader: &ReaderResources,
) -> Result<RunOutcome> {
    let mut admission = package::ReadAdmission::new(reader)?;
    let root = options.workspace.canonicalize().map_err(io)?;
    let probe = admission.resources(&options.plan, limits, "invalid_plan", None)?;
    if !probe.is_plate {
        return Err(fail(
            "invalid_plan",
            "Plate publication requires a frozen plate",
            2,
        ));
    }
    let mut budget = admission.budget(&probe.declared)?;
    let (frozen, plan_bytes): (crate::native_plate::FrozenPlate, _) = admission.typed(
        &options.plan,
        limits
            .max_document_bytes
            .min(probe.declared.max_input_bytes)
            .min(probe.declared.memory_bytes),
        Some(&probe.stamp),
        &mut budget,
        "invalid_plan",
    )?;
    let declared = &frozen.request().resources;
    if *declared != probe.declared {
        return Err(fail(
            "stale_hash",
            "Resource declaration changed after probe",
            5,
        ));
    }
    admission.checkpoint()?;
    crate::native_plate::verify_plate(&frozen, &mut budget)?;
    admission.checkpoint()?;
    let owner = package::plate_owner(&frozen, owner_instance)?;
    if workspace(owner)?.canonicalize().map_err(io)? != root {
        return Err(fail(
            "workspace_mismatch",
            "Attempt belongs to the named original child workspace",
            2,
        ));
    }
    let layout = owner.request().source_binding().layout;
    if layout == m::WorkspaceKind::Scene {
        return Err(fail(
            "unsupported_native_layout",
            "Scene attempt publication requires its own history adapter",
            1,
        ));
    }
    let (policy, policy_bytes): (NativePolicy, _) = admission.typed(
        &options.policy,
        limits.max_document_bytes.min(declared.max_input_bytes),
        None,
        &mut budget,
        "invalid_policy",
    )?;
    policy.validate()?;
    let machine = l::MachineProfile::captured_q2(
        &options.reference_gcode,
        "0d65e5a60c4376349fac905f164869e17187c6a51dc9f597b6562e8dcc77f699",
        limits,
    )?;
    let parameters = json!({"route":"fslicer","owner_instance":owner_instance,
        "plan_sha256":evidence::digest_bytes(&plan_bytes),
        "policy_sha256":evidence::digest_bytes(&policy_bytes),
        "reference_sha256":machine.reference_sha256,
        "implementation_sha256":implementation_identity()});
    admission.checkpoint()?;
    publish(&root, layout, parameters, |directory| {
        admission.checkpoint()?;
        package::write(&directory.join("frozen-plan.json"), &plan_bytes)?;
        package::write(&directory.join("policy.json"), &policy_bytes)?;
        let sources = package::archive_plate_sources(directory, &frozen, limits, &mut budget)?;
        admission.checkpoint()?;
        package::write_json(&directory.join("source-index.json"), &sources)?;
        let mut retention = Retention::new(directory);
        let prepared = compose_plate(&frozen, &policy, &machine, &mut budget, |name, bytes| {
            admission.checkpoint()?;
            retention.write(name, bytes)
        })?;
        let artifact = package::seal_plate(
            directory,
            &frozen,
            owner_instance,
            sources,
            &prepared,
            &policy.limits,
        )?;
        admission.checkpoint()?;
        let eligible = prepared.route.gates.is_empty();
        let gates = prepared.route.gates.clone();
        drop(prepared);
        let plate = package::PlatePackageBinding::for_plate(&frozen, owner_instance)?;
        Ok(RunOutcome { payload: json!({"route":"fslicer", "workspace_layout":layout,
            "attempt":directory, "native_package":artifact, "pipeline_completed":true,
            "selection_eligible":eligible, "plate":plate,
            "gcode":evidence::artifact(&directory.join("native.gcode")).map_err(io)?,
            "request_sha256":frozen.request_sha256(), "candidate_sha256":frozen.candidate_sha256(),
            "gates":gates,"retained_bytes":retention.bytes,
            "reported_estimate_bytes":budget.reported_bytes(),
            "scope":"Complete native plate archive; the native-package verb is the opt-in offline replay. Qualification gates remain. No selection or physical authorization."})
            .as_object().unwrap().clone(), exit_code: if eligible {0} else {1} })
    })
}

/// One existing lock/attempt lifecycle for either immutable input kind.
fn publish(
    root: &Path,
    layout: m::WorkspaceKind,
    parameters: Value,
    execute: impl FnOnce(&Path) -> Result<RunOutcome>,
) -> Result<RunOutcome> {
    let _lock =
        JobLock::acquire(root).map_err(|e| fail("publication_conflict", e.to_string(), 5))?;
    match layout {
        m::WorkspaceKind::Artwork => {
            crate::jobs::load(&root).map_err(|e| fail(e.code, e.message, 2))?;
            let attempt =
                evidence::Attempt::begin(&root, "slice-native", parameters).map_err(io)?;
            let path = attempt.path.clone();
            let mut error = None;
            let result = attempt.run(|directory, record| match execute(directory) {
                Ok(outcome) => {
                    record["ok"] = json!(outcome.exit_code == 0);
                    record["route"] = json!("fslicer");
                    record["native_package"] = outcome.payload["native_package"].clone();
                    record["pipeline_completed"] = json!(true);
                    record["selection_eligible"] = outcome.payload["selection_eligible"].clone();
                    Ok(outcome)
                }
                Err(mut failure) => {
                    failure.attempt = Some(directory.to_path_buf());
                    let retained = evidence::AttemptFailure::new(&failure.code, &failure.message);
                    error = Some(failure);
                    Err(retained)
                }
            });
            if let Some(error) = error {
                return Err(error);
            }
            result.map_err(|e| {
                let mut error = fail(&e.code, e.message, 3);
                error.attempt = Some(path);
                error
            })
        }
        m::WorkspaceKind::Engineered | m::WorkspaceKind::Model | m::WorkspaceKind::Scene => {
            let path = next_engineered(&root)?;
            package::write_json(
                &path.join("start.json"),
                &json!({"schema":"3dp/native-attempt/1",
                "route":"fslicer","state":"running","parameters":parameters}),
            )?;
            let outcome = execute(&path);
            let result = match &outcome {
                Ok(outcome) => {
                    json!({"schema":"3dp/native-attempt/1","route":"fslicer","state":if outcome.exit_code==0 {"completed"} else {"needs_attention"},"ok":outcome.exit_code==0,"payload":outcome.payload})
                }
                Err(error) => {
                    json!({"schema":"3dp/native-attempt/1","route":"fslicer","state":"failed","ok":false,"error":error})
                }
            };
            package::write_json(&path.join("result.json"), &result)?;
            outcome.map_err(|mut error| {
                error.attempt = Some(path);
                error
            })
        }
    }
}
