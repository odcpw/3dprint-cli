//! Captured material-to-command conversion, independent of contact selection.
use super::*;
use crate::{deposition as d, manufacturing as m};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaterialProcess {
    pub sha256: String,
    pub request_sha256: String,
    pub profile_sha256: BTreeMap<String, String>,
    pub effective_settings_sha256: String,
    pub machine_snapshot_sha256: String,
    pub implementation_sha256: String,
    pub source_sha256: BTreeMap<String, String>,
    pub filament_flow_ratio: f64,
    pub filament_diameter_mm: f64,
    pub nominal_volumetric_limit_mm3_s: f64,
    pub scope: String,
}
pub(super) fn resolve(
    frozen: &m::FrozenPlan,
    machine: &MachineProfile,
    l: &d::Limits,
) -> Result<Option<MaterialProcess>, LoweringFailure> {
    let result = from_verified_source(frozen, l)?;
    if let Some(binding) = &result {
        frozen.verify().map_err(|e| fail(&e.code, e.message))?;
        machine.validate(l)?;
        if machine.snapshot_sha256 != binding.machine_snapshot_sha256
            || machine.reference_profile_sha256 != binding.effective_settings_sha256
            || machine.filament_diameter_mm() != binding.filament_diameter_mm
        {
            return Err(fail(
                "material_process",
                "Captured actuator/source binding differs.",
            ));
        }
    }
    Ok(result)
}
/// Private source calculation. Caller has verified the complete frozen source
/// (bridge callers through actual foundation replay). This calculation itself
/// performs no external IO; resolve verifies before returning its result.
pub(super) fn from_verified_source(
    frozen: &m::FrozenPlan,
    l: &d::Limits,
) -> Result<Option<MaterialProcess>, LoweringFailure> {
    let r = frozen.request().declaration();
    from_profiles(
        d::NativeProfiles {
            machine: &r.machine,
            material: &r.material,
            process: &r.process,
            layer_policy: r.layer_policy.as_ref(),
        },
        frozen.request_sha256(),
        l,
    )
}
fn from_profiles(
    r: d::NativeProfiles<'_>,
    request_sha256: &str,
    l: &d::Limits,
) -> Result<Option<MaterialProcess>, LoweringFailure> {
    let profiles = BTreeMap::from([
        ("machine".to_string(), r.machine.profile.sha256.clone()),
        ("process".to_string(), r.process.profile.sha256.clone()),
        ("material".to_string(), r.material.profile.sha256.clone()),
    ]);
    if profiles["machine"] != "ca0a7633d4c8a606e94f769751996d9c0e788ab4945124ba15a77bfec77f8f37"
        || profiles["process"] != "6eb86dbfe027b1bfbb78f2227ad308748ced6850fcf3fb6f1fd69ab67a5fe7db"
        || profiles["material"]
            != "5ffce880a0febc4c6628a848f7fd580a28f76727adeb302119607215e3c91bc9"
    {
        return Ok(None);
    }
    let effective = super::park::effective(l)?;
    let values = &effective["values"];
    let number = |ptr: &str| {
        values.pointer(ptr).and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or(v.as_f64())
        })
    };
    for (ptr, wanted) in [
        ("/filament_flow_ratio/0", 0.98),
        ("/filament_diameter/0", 1.75),
        ("/filament_max_volumetric_speed/0", 14.),
        ("/filament_adaptive_volumetric_speed/0", 0.),
        ("/print_flow_ratio", 1.),
        ("/initial_layer_flow_ratio", 1.),
        ("/top_solid_infill_flow_ratio/0", 1.),
    ] {
        if number(ptr) != Some(wanted) {
            return Err(fail("material_process", "Captured flow branch changed."));
        }
    }
    let mut binding=MaterialProcess {
        sha256:String::new(),request_sha256:request_sha256.into(),profile_sha256:profiles,
        effective_settings_sha256:super::machine::Q2_REFERENCE_PROFILE_SHA256.into(),machine_snapshot_sha256:super::machine::Q2_SNAPSHOT_SHA256.into(),
        implementation_sha256:implementation_sha256(),source_sha256:super::contact::source_hashes(),
        filament_flow_ratio:0.98,filament_diameter_mm:1.75,nominal_volumetric_limit_mm3_s:14.,
        scope:"Shared native intent conversion once; captured print/initial/top factors are 1. No extra sublayer factor or donor-wide role parity is inferred. Startup/purge/retract commands remain separate.".into(),
    };
    binding.sha256 = hash(&binding)?;
    Ok(Some(binding))
}

pub(super) fn resolve_source(
    source: &d::NativeManufacturingSource,
    machine: &MachineProfile,
    l: &d::Limits,
) -> Result<Option<MaterialProcess>, LoweringFailure> {
    if let d::NativeManufacturingSource::Single(frozen) = source {
        return resolve(frozen, machine, l);
    }
    let result = from_profiles(source.profiles()?, source.request_sha256(), l)?;
    if let Some(binding) = &result {
        source.verify()?;
        machine.validate(l)?;
        if machine.snapshot_sha256 != binding.machine_snapshot_sha256
            || machine.reference_profile_sha256 != binding.effective_settings_sha256
            || machine.filament_diameter_mm() != binding.filament_diameter_mm
        {
            return Err(fail(
                "material_process",
                "Captured actuator/plate source binding differs",
            ));
        }
    }
    Ok(result)
}
