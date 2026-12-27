use super::*;
use crate::{
    deposition::{Limits, ScheduleSource},
    evidence::{Artifact, JobLock},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub struct ReopenedPackage {
    pub summary: Value,
    pub execution: ExecutionPlan,
    pub output: LoweredOutput,
    pub audit: AuditReport,
}
fn write(path: &Path, v: &impl serde::Serialize) -> Result<(), LoweringFailure> {
    evidence::write_json(
        path,
        &serde_json::to_value(v).map_err(|e| fail("invalid_document", e.to_string()))?,
    )
    .map_err(|e| fail("publication_conflict", e.to_string()))
}
fn artifact(path: &Path) -> Result<Artifact, LoweringFailure> {
    evidence::artifact(path).map_err(|e| fail("missing_artifact", e.to_string()))
}
pub(super) fn workspace(plan: &ExecutionPlan) -> Result<PathBuf, LoweringFailure> {
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        return Err(fail(
            "not_native_intent",
            "Expected native manufacturing origin.",
        ));
    };
    // FS01's serialized workspace is an immutable, verified generating input.
    let request = serde_json::to_value(intent.manufacturing.single()?.request())
        .map_err(|e| fail("invalid_document", e.to_string()))?;
    request["workspace"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| {
            fail(
                "workspace_mismatch",
                "Frozen manufacturing request has no workspace.",
            )
        })
}
pub fn publish(
    directory: &Path,
    plan: &ExecutionPlan,
    output: &LoweredOutput,
    l: &Limits,
) -> Result<Value, LoweringFailure> {
    let report = audit(plan, output.gcode.as_bytes(), &output.sidecar, l)?;
    let root = workspace(plan)?
        .canonicalize()
        .map_err(|e| fail("workspace_mismatch", e.to_string()))?;
    let parent = directory
        .parent()
        .ok_or_else(|| fail("workspace_mismatch", "Attempt needs a workspace parent."))?
        .canonicalize()
        .map_err(|e| fail("workspace_mismatch", e.to_string()))?;
    let name = parent.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if parent.parent() != Some(root.as_path()) || !matches!(name, "print" | "attempts") {
        return Err(fail(
            "workspace_mismatch",
            "Publish inside the frozen workspace's print/ or attempts/ directory.",
        ));
    }
    let _lock = JobLock::acquire(&root).map_err(|e| fail("publication_conflict", e.to_string()))?;
    if name == "attempts" {
        crate::jobs::load(&root).map_err(|e| fail(e.code, e.message))?;
        let mut next = 0u32;
        for item in
            fs::read_dir(&parent).map_err(|e| fail("publication_conflict", e.to_string()))?
        {
            let entry = item.map_err(|e| fail("publication_conflict", e.to_string()))?;
            if entry
                .file_type()
                .map_err(|e| fail("publication_conflict", e.to_string()))?
                .is_dir()
            {
                if let Some(n) = entry
                    .file_name()
                    .to_str()
                    .and_then(|s| s.split('-').next())
                    .and_then(|s| s.parse::<u32>().ok())
                {
                    next = next.max(n);
                }
            }
        }
        let next = next
            .checked_add(1)
            .ok_or_else(|| fail("publication_conflict", "Attempt counter overflow."))?;
        let expected = parent.join(format!("{next:04}-slice-native"));
        if parent.join(
            directory
                .file_name()
                .ok_or_else(|| fail("publication_conflict", "Missing attempt name."))?,
        ) != expected
            || directory.exists()
        {
            return Err(fail(
                "publication_conflict",
                format!(
                    "Artwork publication requires the next existing-lifecycle path: {}",
                    expected.display()
                ),
            ));
        }
        let attempt = evidence::Attempt::begin(
            &root,
            "slice-native",
            json!({"execution_sha256":plan.sha256,"route":"fslicer"}),
        )
        .map_err(|e| fail("publication_conflict", e.to_string()))?;
        let mut failure = None;
        let result = attempt.run(|path, record| {
            match publish_members(path, plan, output, l, &report, &root) {
                Ok(payload) => {
                    record["ok"] = json!(report.complete);
                    record["native_summary"] = payload["native_bundle"].clone();
                    record["execution_sha256"] = json!(plan.sha256);
                    record["selection_eligible"] = json!(report.complete);
                    Ok(payload)
                }
                Err(error) => {
                    let e = evidence::AttemptFailure::new(&error.code, &error.message);
                    failure = Some(error);
                    Err(e)
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        return result.map_err(|e| fail(&e.code, e.message));
    }
    let crate::deposition::ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    if intent
        .manufacturing
        .single()?
        .request()
        .source_binding()
        .layout
        == crate::manufacturing::WorkspaceKind::Artwork
    {
        return Err(fail(
            "workspace_mismatch",
            "Artwork output belongs in its job's attempts lifecycle.",
        ));
    }
    fs::create_dir(directory).map_err(|e| fail("publication_conflict", e.to_string()))?;
    publish_members(directory, plan, output, l, &report, &root)
}

fn publish_members(
    directory: &Path,
    plan: &ExecutionPlan,
    output: &LoweredOutput,
    l: &Limits,
    report: &AuditReport,
    root: &Path,
) -> Result<Value, LoweringFailure> {
    let directory = directory
        .canonicalize()
        .map_err(|e| fail("publication_conflict", e.to_string()))?;
    write(&directory.join("execution.json"), plan)?;
    write(&directory.join("subspans.json"), &output.sidecar)?;
    let pending = directory.join(".native.gcode.pending");
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&pending)
        .map_err(|e| fail("publication_conflict", e.to_string()))?;
    f.write_all(output.gcode.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(|e| fail("publication_conflict", e.to_string()))?;
    drop(f);
    evidence::publish_no_replace(&pending, &directory.join("native.gcode"))
        .map_err(|e| fail("publication_conflict", e.to_string()))?;
    // Reopen final bytes, rather than auditing only an in-memory emitter result.
    let exact = read_bytes(&directory.join("native.gcode"), l.max_input_bytes)?;
    let reopened = audit(
        plan,
        &exact,
        &read_json(&directory.join("subspans.json"), l)?,
        l,
    )?;
    if &reopened != report {
        return Err(fail(
            "audit_mismatch",
            "Published bytes do not reproduce the original audit.",
        ));
    }
    write(&directory.join("audit.json"), &reopened)?;
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    let summary = json!({"schema":"3dp/native-slice-bundle/1","route":"fslicer","workspace":root,
        "workspace_layout":intent.manufacturing.single()?.request().source_binding().layout,
        "manufacturing_request_sha256":intent.manufacturing.request_sha256(),
        "implementation_sha256":implementation_sha256(),"execution":artifact(&directory.join("execution.json"))?,
        "gcode":artifact(&directory.join("native.gcode"))?,"sidecar":artifact(&directory.join("subspans.json"))?,"audit":artifact(&directory.join("audit.json"))?,
        "source_model":intent.manufacturing.single()?.request().source_binding().accepted_nominal,
        "complete":report.complete,"nominal_geometry_verified":report.nominal_geometry_verified});
    write(&directory.join("summary.json"), &summary)?;
    let record = json!({"schema":"3dp/native-slice-record/1","route":"fslicer","ok":report.complete,
        "summary":artifact(&directory.join("summary.json"))?,"gates":[{"id":"native_output","ok":report.complete,"detail":report.unresolved}],
        "input_profiles":[intent.manufacturing.single()?.request().declaration().machine.profile,intent.manufacturing.single()?.request().declaration().material.profile,intent.manufacturing.single()?.request().declaration().process.profile]});
    write(&directory.join("slice-record.json"), &record)?;
    Ok(
        json!({"native_bundle":artifact(&directory.join("summary.json"))?,"output_audit":report,"selection_eligible":report.complete}),
    )
}
fn bound(v: &Value, base: &Path, l: &Limits) -> Result<PathBuf, LoweringFailure> {
    let a: Artifact =
        serde_json::from_value(v.clone()).map_err(|e| fail("invalid_document", e.to_string()))?;
    let path = base
        .join(a.path)
        .canonicalize()
        .map_err(|e| fail("missing_artifact", e.to_string()))?;
    if path.parent() != Some(base) {
        return Err(fail(
            "package_mismatch",
            "Native package members must remain in the same immutable attempt directory.",
        ));
    }
    if evidence::digest_bytes(&read_bytes(&path, l.max_document_bytes)?) != a.sha256 {
        return Err(fail("stale_hash", format!("{} changed.", path.display())));
    }
    Ok(path)
}
pub fn read_package(directory: &Path, l: &Limits) -> Result<ReopenedPackage, LoweringFailure> {
    let base = directory
        .canonicalize()
        .map_err(|e| fail("missing_input", e.to_string()))?;
    let summary: Value = read_json(&base.join("summary.json"), l)?;
    if summary["schema"] != "3dp/native-slice-bundle/1" || summary["route"] != "fslicer" {
        return Err(fail(
            "invalid_document",
            "Expected a native FSlicer bundle, never a donor route label.",
        ));
    }
    let plan = ExecutionPlan::read(&bound(&summary["execution"], &base, l)?, l)?;
    let gcode = String::from_utf8(read_bytes(
        &bound(&summary["gcode"], &base, l)?,
        l.max_input_bytes,
    )?)
    .map_err(|e| fail("invalid_document", e.to_string()))?;
    let sidecar = read_json(&bound(&summary["sidecar"], &base, l)?, l)?;
    let saved: AuditReport = read_json(&bound(&summary["audit"], &base, l)?, l)?;
    let current = audit(&plan, gcode.as_bytes(), &sidecar, l)?;
    let ScheduleSource::Native { intent } = &plan.schedule.source else {
        unreachable!()
    };
    if current != saved
        || summary["complete"] != current.complete
        || summary["nominal_geometry_verified"] != current.nominal_geometry_verified
        || summary["implementation_sha256"] != implementation_sha256()
        || summary["workspace"] != json!(workspace(&plan)?)
        || summary["manufacturing_request_sha256"] != intent.manufacturing.request_sha256()
        || summary["workspace_layout"]
            != json!(
                intent
                    .manufacturing
                    .single()?
                    .request()
                    .source_binding()
                    .layout
            )
        || summary["source_model"]
            != json!(
                intent
                    .manufacturing
                    .single()?
                    .request()
                    .source_binding()
                    .accepted_nominal
            )
    {
        return Err(fail(
            "audit_mismatch",
            "Saved native bundle claim differs from exact-byte revalidation.",
        ));
    }
    if base
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|s| s == "attempts")
    {
        let start: Value = read_json(&base.join("start.json"), l)?;
        let result: Value = read_json(&base.join("result.json"), l)?;
        let attempt = base.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let job = artifact(&workspace(&plan)?.join("job.json"))?;
        let summary_artifact = artifact(&base.join("summary.json"))?;
        if start["schema"] != "3dp/attempt/1"
            || result["schema"] != "3dp/attempt/1"
            || start["attempt"] != attempt
            || result["attempt"] != attempt
            || start["command"] != "slice-native"
            || result["command"] != "slice-native"
            || start["job_spec"] != json!(job)
            || result["job_spec"] != json!(job)
            || start["parameters"]["execution_sha256"] != plan.sha256
            || result["execution_sha256"] != plan.sha256
            || result["native_summary"] != json!(summary_artifact)
            || result["ok"] != current.complete
            || result["selection_eligible"] != current.complete
            || result["state"]
                != if current.complete {
                    "completed"
                } else {
                    "needs_attention"
                }
        {
            return Err(fail(
                "attempt_mismatch",
                "Artwork output lacks its exact job-bound terminal native attempt lifecycle.",
            ));
        }
    }
    Ok(ReopenedPackage {
        summary,
        execution: plan,
        output: LoweredOutput { gcode, sidecar },
        audit: current,
    })
}
