//! Evidence maturity attached to each simulation capability.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Clone, Debug, Deserialize)]
struct Capability {
    id: String,
    level: u8,
    model: String,
    equation: String,
    checks: Vec<String>,
    validation: String,
    constants: Vec<String>,
    sources: Vec<String>,
    photo: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct CapabilityReport {
    pub id: String,
    pub level: String,
    pub model: String,
    pub equation: String,
    pub validation: String,
    pub photo_calibration: String,
    pub sources: Vec<String>,
}

fn definitions() -> &'static [Capability] {
    static DEFINITIONS: OnceLock<Vec<Capability>> = OnceLock::new();
    DEFINITIONS.get_or_init(|| {
        serde_json::from_str(include_str!("capabilities.json"))
            .expect("shipped physics capability definitions are valid JSON")
    })
}

fn canonical_parameter(name: &str) -> &str {
    match name {
        "compliance_scale" => "calibration.compliance_scale",
        "part_fan_air_speed_m_s" => "machine.part_fan_air_speed_m_s",
        "aux_fan_air_speed_m_s" => "machine.aux_fan_air_speed_m_s",
        "contact_conductance_w_m2k" => "machine.contact_conductance_w_m2k",
        "top_surface_h_fan_w_m2k" => "machine.top_surface_h_fan_w_m2k",
        "passive_chamber_c" => "machine.passive_chamber_c",
        "nozzle_exit_drop_c" => "machine.nozzle_exit_drop_c",
        "plateau_modulus_pa" => "material.healing.plateau_modulus_pa",
        "resonance_x_hz" => "motion.resonance_x_hz",
        "resonance_y_hz" => "motion.resonance_y_hz",
        "squeeze_fill_top" => "appearance.squeeze_fill_top",
        "squeeze_fill_free" => "appearance.squeeze_fill_free",
        "pressure_advance_default_s" => "extrusion.pressure_advance_default_s",
        "melt_capacity_mm3_s" => "extrusion.melt_capacity_mm3_s",
        "string_min_diameter_mm" => "appearance.string_min_diameter_mm",
        _ => name,
    }
}

/// A failed self-check always lowers the capability to L0, even if a constant was calibrated.
pub fn registry<'a>(
    overridden: impl IntoIterator<Item = &'a str>,
    calibrated: bool,
    failed_checks: impl IntoIterator<Item = &'a str>,
) -> Vec<CapabilityReport> {
    let fitted: Vec<&str> = overridden.into_iter().map(canonical_parameter).collect();
    let failed: HashSet<&str> = failed_checks.into_iter().collect();
    const LEVELS: [&str; 4] = [
        "L0 literature",
        "L1 verified",
        "L2 validated",
        "L3 calibrated",
    ];
    definitions()
        .iter()
        .map(|cap| {
            let failed_here = cap
                .checks
                .iter()
                .any(|check| failed.contains(check.as_str()));
            let fitted_here = calibrated
                && cap.constants.iter().any(|constant| {
                    fitted.iter().any(|fitted| {
                        *fitted == constant
                            || fitted
                                .strip_prefix(constant)
                                .is_some_and(|suffix| suffix.starts_with('.'))
                    })
                });
            let level = if failed_here {
                0
            } else if fitted_here {
                3
            } else {
                cap.level as usize
            };
            CapabilityReport {
                id: cap.id.clone(),
                level: LEVELS[level].to_string(),
                model: cap.model.clone(),
                equation: cap.equation.clone(),
                validation: cap.validation.clone(),
                photo_calibration: cap.photo.clone(),
                sources: cap.sources.clone(),
            }
        })
        .collect()
}
