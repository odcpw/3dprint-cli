//! Bounded specialization of the retained profile's end template. No firmware
//! macro is expanded or declared resolved by this profile-level operation.
use super::*;
use crate::manufacturing::{FrozenPlan, ProfileIdentity};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(super) fn effective(l: &Limits) -> Result<Value, LoweringFailure> {
    let bytes = include_bytes!("q2-effective-settings.json");
    if bytes.len() as u64 > l.max_document_bytes.min(l.max_input_bytes) {
        return Err(fail(
            "budget_exceeded",
            "Retained effective settings exceed read budget.",
        ));
    }
    if evidence::digest_bytes(bytes) != machine::Q2_REFERENCE_PROFILE_SHA256 {
        return Err(fail(
            "stale_hash",
            "Retained FS00 effective settings changed.",
        ));
    }
    serde_json::from_slice(bytes).map_err(|e| fail("invalid_document", e.to_string()))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParkPolicy {
    pub machine: ProfileIdentity,
    pub template_pointer: String,
    pub template: String,
    pub height_pointer: String,
    pub printable_height_mm: f64,
    pub effective_settings_sha256: String,
}
pub fn resolve_park_policy(f: &FrozenPlan, l: &Limits) -> Result<ParkPolicy, LoweringFailure> {
    let d = f.request().declaration();
    resolve_profile(&d.machine, d.resources.max_input_bytes, l)
}
pub(super) fn resolve_source(
    source: &crate::deposition::NativeManufacturingSource,
    l: &Limits,
) -> Result<ParkPolicy, LoweringFailure> {
    resolve_profile(
        source.profiles()?.machine,
        source.resources().max_input_bytes,
        l,
    )
}
fn resolve_profile(
    machine: &ProfileIdentity,
    max_input_bytes: u64,
    l: &Limits,
) -> Result<ParkPolicy, LoweringFailure> {
    let bytes = read_bytes(
        &machine.profile.path,
        l.max_document_bytes
            .min(l.max_input_bytes)
            .min(max_input_bytes),
    )?;
    if evidence::digest_bytes(&bytes) != machine.profile.sha256 {
        return Err(fail("stale_hash", "Machine park profile changed."));
    }
    let p: Value =
        serde_json::from_slice(&bytes).map_err(|e| fail("invalid_document", e.to_string()))?;
    let retained = effective(l)?;
    let template = p["machine_end_gcode"]
        .as_str()
        .ok_or_else(|| fail("park_profile", "Missing /machine_end_gcode."))?;
    if Some(template) != retained["values"]["machine_end_gcode"].as_str() {
        return Err(fail(
            "unsupported_park_template",
            "End template differs from the bounded FS00 grammar; it is not guessed or ignored.",
        ));
    }
    let height = p["printable_height"]
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| p["printable_height"].as_f64())
        .filter(|v| v.is_finite() && *v > 0.)
        .ok_or_else(|| fail("park_profile", "Missing positive /printable_height."))?;
    Ok(ParkPolicy {
        machine: machine.clone(),
        template_pointer: "/machine_end_gcode".into(),
        template: template.into(),
        height_pointer: "/printable_height".into(),
        printable_height_mm: height,
        effective_settings_sha256: machine::Q2_REFERENCE_PROFILE_SHA256.into(),
    })
}

impl ParkPolicy {
    pub(super) fn render(&self, top: f64) -> Result<Vec<String>, LoweringFailure> {
        let h = self.printable_height_mm;
        if !top.is_finite() || top < 0. || top > h {
            return Err(fail(
                "park_bounds",
                "Object top exceeds bound printable height.",
            ));
        }
        // These literal expressions are from the equality-checked template,
        // not new machine constants or a general-purpose template interpreter.
        let mut out = Vec::new();
        let mut include = true;
        for line in self.template.lines() {
            match line {
                "{if max_layer_z + 3 > max_print_height}" => {
                    include = top + 3. > h;
                    continue;
                }
                "{else}" => {
                    include = !include;
                    continue;
                }
                "{endif}" => {
                    include = true;
                    continue;
                }
                _ => {}
            }
            if !include {
                continue;
            }
            let line = if let Some(s) = line.strip_prefix("{if max_layer_z < max_print_height / 2}")
            {
                let (a, b) = s
                    .split_once("{else}")
                    .ok_or_else(|| fail("park_profile", "Missing bounded end branch."))?;
                if top < h / 2. {
                    a
                } else {
                    b.strip_suffix("{endif}").unwrap()
                }
            } else {
                line
            };
            let command = line
                .replace("[current_extruder]", "0")
                .replace(
                    "{min(max_print_height, max_layer_z + 3)}",
                    &(h.min(top + 3.)).to_string(),
                )
                .replace("{max_print_height / 2 + 10}", &(h / 2. + 10.).to_string())
                .replace("{max_layer_z + 3}", &(top + 3.).to_string())
                .replace("{max_print_height}", &h.to_string());
            if command.contains(['{', '}', '[', ']']) {
                return Err(fail("park_profile", "Unresolved end template expression."));
            }
            if let Some(command) = machine::clean(&command) {
                out.push(command);
            }
        }
        Ok(out)
    }

    pub(super) fn ending(
        &self,
        top: f64,
        machine: &MachineProfile,
    ) -> Result<Vec<(usize, String)>, LoweringFailure> {
        let mut rendered = self.render(top)?;
        // A bare high-object Z branch otherwise inherits the preceding XY F.
        // Establish an explicit, captured-axis-limited feed in the ordered view.
        let mut modal_feed_mm_s = None;
        for c in &mut rendered {
            if c.starts_with("G1 Z") && !c.contains(" F") {
                let inherited = modal_feed_mm_s.ok_or_else(|| {
                    fail(
                        "park_profile",
                        "High-object park has no source-bound modal feed.",
                    )
                })?;
                c.push_str(&format!(
                    " F{}",
                    machine.max_z_feed_mm_s().min(inherited) * 60.
                ));
            }
            if c.starts_with("G0 ") || c.starts_with("G1 ") {
                if let Some(f) = c.split_whitespace().find_map(|w| w.strip_prefix('F')) {
                    modal_feed_mm_s = Some(
                        f.parse::<f64>()
                            .map_err(|_| fail("park_profile", "Invalid template feed."))?
                            / 60.,
                    );
                }
            }
        }
        let reference = machine.ending();
        if rendered.len() > reference.len() {
            return Err(fail(
                "park_profile",
                "Template exceeds retained end commands.",
            ));
        }
        Ok(reference
            .into_iter()
            .enumerate()
            .map(|(i, (line, raw))| (line, rendered.get(i).cloned().unwrap_or(raw)))
            .filter(|(_, raw)| !raw.starts_with("M73 "))
            .collect())
    }
}
