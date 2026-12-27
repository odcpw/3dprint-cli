//! Reduced mechanical estimates for deposited sections and explicit load cases.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MechanicalError {
    pub code: &'static str,
    pub message: &'static str,
}

impl MechanicalError {
    fn new(code: &'static str, message: &'static str) -> Self {
        Self { code, message }
    }
}

fn finite(value: f64, name: &'static str, positive: bool) -> Result<f64, MechanicalError> {
    if !value.is_finite() || (positive && value <= 0.0) {
        return Err(MechanicalError::new("invalid_argument", name));
    }
    Ok(value)
}

pub fn maxwell_stress(
    previous_mpa: f64,
    strain_increment: f64,
    dt_s: f64,
    modulus_mpa: f64,
    relaxation_s: f64,
) -> f64 {
    if dt_s <= 0.0 {
        return previous_mpa + modulus_mpa * strain_increment;
    }
    if relaxation_s <= 0.0 {
        return 0.0;
    }
    let relaxation = (-dt_s / relaxation_s).exp();
    previous_mpa * relaxation
        + modulus_mpa * strain_increment * relaxation_s / dt_s * (1.0 - relaxation)
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct AdhesionEstimate {
    pub available_bending_energy_j_m2: f64,
    pub interface_fracture_energy_j_m2: Option<f64>,
    pub energy_ratio: Option<f64>,
    pub status: &'static str,
    pub scope: &'static str,
}

pub fn adhesion(
    curvature_per_m: f64,
    height_mm: f64,
    modulus_mpa: f64,
    poisson: f64,
    fracture_j_m2: Option<f64>,
) -> AdhesionEstimate {
    let rigidity =
        modulus_mpa * 1e6 * (height_mm * 1e-3).powi(3) / (12.0 * (1.0 - poisson * poisson));
    let energy = 0.5 * rigidity * curvature_per_m.powi(2);
    AdhesionEstimate {
        available_bending_energy_j_m2: energy,
        interface_fracture_energy_j_m2: fracture_j_m2,
        energy_ratio: fracture_j_m2.filter(|v| *v > 0.0).map(|v| energy / v),
        status: if fracture_j_m2.is_some_and(|v| v != 0.0) {
            "conditional_energy_estimate"
        } else {
            "adhesion_unmeasured"
        },
        scope: "Full-release bending-energy bound; initiation defects, adhesion variation and crack propagation unmodelled.",
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct BeamSection {
    pub start_mm: f64,
    pub end_mm: f64,
    pub rigidity_n_mm2: f64,
    pub section_modulus_mm3: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    Cantilever,
    SimplySupported,
}

impl Boundary {
    pub fn parse(value: &str) -> Result<Self, MechanicalError> {
        match value {
            "cantilever" => Ok(Self::Cantilever),
            "simply_supported" => Ok(Self::SimplySupported),
            _ => Err(MechanicalError::new(
                "invalid_boundary",
                "Use cantilever or simply_supported beam conditions.",
            )),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BeamResult {
    pub deflection_mm: f64,
    pub stiffness_n_mm: Option<f64>,
    pub maximum_bending_stress_mpa: f64,
    pub strength_mpa: Option<f64>,
    pub strength_utilization: Option<f64>,
    pub small_deflection_ratio: f64,
    pub valid_small_deflection: bool,
    pub scope: &'static str,
}

/// Integrates M(x)^2/EI(x) exactly for piecewise-constant section rigidity.
pub fn beam(
    sections: &[BeamSection],
    length_mm: f64,
    force_n: f64,
    boundary: Boundary,
    strength_mpa: Option<f64>,
) -> Result<BeamResult, MechanicalError> {
    let length = finite(
        length_mm,
        "beam length must be a finite positive number.",
        true,
    )?;
    let force = finite(force_n, "load must be a finite number.", false)?;
    let unit_moment = |x: f64| match boundary {
        Boundary::Cantilever => length - x,
        Boundary::SimplySupported => x.min(length - x) / 2.0,
    };
    let mut flexibility = 0.0;
    let mut stress: f64 = 0.0;
    let mut end: f64 = 0.0;
    for section in sections {
        let a = section.start_mm;
        let b = section.end_mm;
        let ei = finite(
            section.rigidity_n_mm2,
            "flexural rigidity must be a finite positive number.",
            true,
        )?;
        if (a - end).abs() > 1e-6 || b <= a || b > length + 1e-6 {
            return Err(MechanicalError::new(
                "invalid_sections",
                "Beam sections must cover its length continuously.",
            ));
        }
        let modulus = finite(
            section.section_modulus_mm3,
            "section modulus must be a finite positive number.",
            true,
        )?;
        let mut cuts = vec![a];
        if a < length / 2.0 && length / 2.0 < b {
            cuts.push(length / 2.0);
        }
        cuts.push(b);
        for pair in cuts.windows(2) {
            let (x, y) = (pair[0], pair[1]);
            let (ma, mb) = (unit_moment(x), unit_moment(y));
            flexibility += (y - x) * (ma * ma + ma * mb + mb * mb) / (3.0 * ei);
            stress = stress.max(force.abs() * ma.max(mb) / modulus);
        }
        end = b;
    }
    if (end - length).abs() > 1e-6 {
        return Err(MechanicalError::new(
            "invalid_sections",
            "Beam sections do not cover its entire length.",
        ));
    }
    let deflection = force * flexibility;
    Ok(BeamResult {
        deflection_mm: deflection,
        stiffness_n_mm: (flexibility != 0.0).then(|| 1.0 / flexibility),
        maximum_bending_stress_mpa: stress,
        strength_mpa,
        strength_utilization: strength_mpa
            .filter(|v| *v != 0.0)
            .map(|strength| stress / strength),
        small_deflection_ratio: deflection.abs() / length,
        valid_small_deflection: deflection.abs() < 0.05 * length,
        scope: "Euler-Bernoulli small-deflection beam with declared restraints/load; no impact, notches or large-strain fracture.",
    })
}

/// Geometry and material that the simulator provides to the beam assessor.
#[derive(Clone, Copy, Debug)]
pub struct DepositedRoad {
    pub start_mm: [f64; 3],
    pub end_mm: [f64; 3],
    pub width_mm: f64,
    pub height_mm: f64,
    pub area_mm2: f64,
    pub weld: f64,
}

impl DepositedRoad {
    pub fn length_mm(&self) -> f64 {
        let d = [
            self.end_mm[0] - self.start_mm[0],
            self.end_mm[1] - self.start_mm[1],
            self.end_mm[2] - self.start_mm[2],
        ];
        (d.iter().map(|v| v * v).sum::<f64>()).sqrt()
    }
}

#[derive(Clone, Debug, Default)]
pub struct MaterialProperties {
    pub modulus_along_mpa: Option<f64>,
    pub modulus_across_mpa: Option<f64>,
    pub strength_mpa: Option<f64>,
    pub creep_relaxation_s: Option<f64>,
    pub evidence: Vec<Value>,
}

#[derive(Clone, Debug)]
pub struct LoadCase {
    pub id: Value,
    pub selected_road_indices: Vec<usize>,
    pub box_mm: [[f64; 3]; 2],
    pub axis: usize,
    pub deflection_axis: usize,
    pub sections: usize,
    pub force_n: f64,
    pub boundary: Boundary,
    pub hold_seconds: f64,
}

/// Computes the exact JSON payload of one user-declared mechanical case.
pub fn assess_case(
    roads: &[DepositedRoad],
    material: &MaterialProperties,
    case: &LoadCase,
) -> Result<Value, MechanicalError> {
    if case.axis > 2 || case.deflection_axis > 2 || case.axis == case.deflection_axis {
        return Err(MechanicalError::new(
            "invalid_load_axis",
            "Beam and deflection axes must be distinct XYZ axes.",
        ));
    }
    let (low, high) = (case.box_mm[0][case.axis], case.box_mm[1][case.axis]);
    let length = high - low;
    let count = case.sections.clamp(4, 128);
    let step = length / count as f64;
    let Some(e_long) = material.modulus_along_mpa.filter(|v| *v != 0.0) else {
        return Ok(json!({"id":case.id,"status":"material_moduli_missing","result":null}));
    };
    let Some(e_cross) = material.modulus_across_mpa.filter(|v| *v != 0.0) else {
        return Ok(json!({"id":case.id,"status":"material_moduli_missing","result":null}));
    };
    let mut bins: Vec<Vec<(f64, f64, f64, f64)>> = vec![vec![]; count];
    for &index in &case.selected_road_indices {
        let Some(road) = roads.get(index) else {
            continue;
        };
        let mid = std::array::from_fn::<f64, 3, _>(|axis| {
            (road.start_mm[axis] + road.end_mm[axis]) / 2.0
        });
        let (mut lo, mut hi) = if road.start_mm[case.axis] < road.end_mm[case.axis] {
            (road.start_mm[case.axis], road.end_mm[case.axis])
        } else {
            (road.end_mm[case.axis], road.start_mm[case.axis])
        };
        if hi - lo < 1e-9 {
            lo = mid[case.axis]
                - if case.axis == 2 {
                    road.height_mm
                } else {
                    road.width_mm
                } / 2.0;
            hi = 2.0 * mid[case.axis] - lo;
        }
        let start = (((lo - low) / step) as isize).max(0) as usize;
        let stop = (((hi - low) / step) as isize).clamp(0, count as isize - 1) as usize;
        let cosine = if case.axis == 2 {
            0.0
        } else {
            (road.end_mm[case.axis] - road.start_mm[case.axis]).abs() / road.length_mm().max(1e-9)
        };
        let modulus = 1.0 / (cosine * cosine / e_long + (1.0 - cosine * cosine) / e_cross);
        let modulus = if case.axis == 2 && road.weld >= 0.0 {
            modulus * road.weld.max(0.01)
        } else {
            modulus
        };
        for (bin, parts) in bins.iter_mut().enumerate().take(stop + 1).skip(start) {
            let j = bin as f64;
            let share =
                (hi.min(low + (j + 1.0) * step) - lo.max(low + j * step)).max(0.0) / (hi - lo);
            let area = road.area_mm2 * road.length_mm() * share / step;
            let thickness = if case.deflection_axis == 2 {
                road.height_mm
            } else {
                road.width_mm
            };
            if area > 0.0 {
                parts.push((area, mid[case.deflection_axis], thickness, modulus));
            }
        }
    }
    let mut sections = Vec::with_capacity(count);
    for (index, parts) in bins.iter().enumerate() {
        if parts.is_empty() {
            return Ok(json!({"id":case.id,"status":"disconnected_section","result":null}));
        }
        let ea: f64 = parts.iter().map(|(area, _, _, e)| area * e).sum();
        let neutral: f64 = parts
            .iter()
            .map(|(area, z, _, e)| area * e * z)
            .sum::<f64>()
            / ea;
        let ei: f64 = parts
            .iter()
            .map(|(area, z, h, e)| e * area * ((z - neutral).powi(2) + h * h / 12.0))
            .sum();
        let c = parts
            .iter()
            .map(|(_, z, h, _)| (z - neutral).abs() + h / 2.0)
            .fold(0.0_f64, f64::max);
        let emax = parts.iter().map(|p| p.3).fold(0.0_f64, f64::max);
        sections.push(BeamSection {
            start_mm: index as f64 * step,
            end_mm: (index + 1) as f64 * step,
            rigidity_n_mm2: ei,
            section_modulus_mm3: ei / (emax * c),
        });
    }
    let mut result = serde_json::to_value(beam(
        &sections,
        length,
        case.force_n,
        case.boundary,
        material.strength_mpa,
    )?)
    .expect("beam result serializes");
    let duration = finite(
        case.hold_seconds,
        "load duration must be a finite number.",
        false,
    )?;
    if duration < 0.0 {
        return Err(MechanicalError::new(
            "invalid_load_duration",
            "Load duration must be nonnegative.",
        ));
    }
    let deflection = result["deflection_mm"].as_f64().unwrap_or(0.0);
    result["creep"] = json!({
        "hold_seconds": duration,
        "status": if material.creep_relaxation_s.is_some_and(|v| v != 0.0) {"conditional_maxwell_estimate"} else {"unmeasured"},
        "deflection_mm": material.creep_relaxation_s.filter(|v| *v != 0.0).map(|tau| deflection*(1.0+duration/tau)),
        "scope": "Linear Maxwell creep under constant force; requires measured time/temperature-specific relaxation."
    });
    let max_section = (0..3)
        .filter(|&axis| axis != case.axis)
        .map(|axis| case.box_mm[1][axis] - case.box_mm[0][axis])
        .fold(0.0_f64, f64::max);
    let slenderness = length / max_section;
    result["slenderness"] = json!(slenderness);
    Ok(json!({
        "id":case.id,
        "status":"conditional_estimate",
        "sections":sections,
        "result":result,
        "valid_beam_geometry":slenderness>=10.0,
        "material_evidence":material.evidence,
        "limitations":[
            "Road intersections can overcount occupied section.",
            "Weld healing scales transverse stiffness as an unvalidated approximation.",
            "Material constants and boundary conditions require physical validation."
        ]
    }))
}

pub fn assess(
    roads: &[DepositedRoad],
    material: &MaterialProperties,
    cases: &[LoadCase],
) -> Result<Value, MechanicalError> {
    if cases.len() > 32 {
        return Err(MechanicalError::new(
            "mechanical_budget",
            "At most 32 mechanical load cases.",
        ));
    }
    let rows: Vec<_> = cases
        .iter()
        .map(|case| assess_case(roads, material, case))
        .collect::<Result<_, _>>()?;
    Ok(json!({"schema":"3dp/mechanics/1","cases":rows}))
}

#[derive(Clone, Copy, Debug)]
pub struct StrandGeometry {
    pub start: [f64; 3],
    pub end: [f64; 3],
    pub z_mm: f64,
    pub height_mm: f64,
    pub width_mm: f64,
    pub support_fraction: f64,
    pub deposit_time_s: f64,
}

/// Tracks completed unsupported chains; the caller supplies the viscous sag law.
#[derive(Clone, Default)]
pub struct LiveStrands {
    first: usize,
    spans: HashMap<usize, (usize, usize, Option<usize>, Option<usize>)>,
    cache: HashMap<(usize, usize, i64), f64>,
    pub changed_contacts: usize,
}

impl LiveStrands {
    /// Retained heap only; inline fields are counted by the owning checkpoint.
    #[doc(hidden)]
    pub fn checkpoint_heap(
        &self,
        m: &mut impl crate::memory::CapacityMeter,
    ) -> Result<(), crate::simulation::SimFailure> {
        m.map(&self.spans)?;
        m.map(&self.cache)?;
        Ok(())
    }

    pub fn close_chain(&mut self, roads: &[StrandGeometry], support_floor: f64) {
        let mut i = self.first;
        while i < roads.len() {
            if roads[i].support_fraction >= support_floor {
                i += 1;
                continue;
            }
            let mut j = i;
            while j + 1 < roads.len() && roads[j + 1].support_fraction < support_floor {
                j += 1;
            }
            let before = (i > self.first).then_some(i.saturating_sub(1));
            let after = (j + 1 < roads.len()).then_some(j + 1);
            if before.is_some() || after.is_some() {
                for k in i..=j {
                    self.spans.insert(k, (i, j, before, after));
                }
            }
            i = j + 1;
        }
        self.first = roads.len();
    }

    pub fn drop_mm(
        &mut self,
        roads: &[StrandGeometry],
        index: usize,
        time_s: f64,
        first_bottom_mm: f64,
        sag_amplitude: impl Fn(usize, usize, Option<usize>, Option<usize>, f64) -> f64,
    ) -> f64 {
        let Some(&(i, j, before, after)) = self.spans.get(&index) else {
            return 0.0;
        };
        let age = (time_s - roads[i].deposit_time_s).max(0.0);
        let key = (i, j, (age * 20.0) as i64);
        let amplitude = *self
            .cache
            .entry(key)
            .or_insert_with(|| sag_amplitude(i, j, before, after, age.min(60.0)));
        let start = roads[i].start;
        let end = roads[j].end;
        let chord = distance(start, end);
        let r = roads[index];
        let point = [
            (r.start[0] + r.end[0]) / 2.0,
            (r.start[1] + r.end[1]) / 2.0,
            r.z_mm,
        ];
        let anchor = if before.is_some() { start } else { end };
        let fraction = (distance(point, anchor) / chord.max(1e-9)).min(1.0);
        let shape = if before.is_some() && after.is_some() {
            16.0 * fraction * fraction * (1.0 - fraction).powi(2)
        } else {
            fraction * fraction * (6.0 - 4.0 * fraction + fraction * fraction) / 3.0
        };
        (amplitude * shape).min((r.z_mm - r.height_mm - first_bottom_mm).max(0.0))
    }
}

fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f64>().sqrt()
}
