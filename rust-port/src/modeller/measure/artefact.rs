//! Sub-printable thickness artefacts: creases, folds, coincident sheets and self-contact.
//!
//! Meshy surfaces carry micro-folds (sliver triangles meeting at a sharp ridge), doubled
//! sheets and touching shells. An inward thickness ray from such a face leaves the material
//! microns later, so a thickness screen reports a "wall" of 0.001-0.005 mm that no slicer
//! deposits and no user can thicken. These hits are classified here, by one stated rule
//! shared by the dense wall map (`model prepare` residuals) and the FM09 slice-feedback
//! screen, so they are reported separately instead of posing as thin walls.
//!
//! Rule: a measured thickness `t` is an **artefact** when `t < max_mm` (a declared value far
//! below any printable width) **and** one geometric witness holds for the face the probe
//! left the material through (its exit face):
//!
//! - `coincident_sheet`: the exit face is antiparallel to the probe face within
//!   `sheet_max_angle_deg`: two sheets lying on top of each other.
//! - `self_contact`: the exit face belongs to another shell: two shells touching.
//! - `fold`: the exit face lies in the probe face's two-ring neighbourhood (it shares a vertex
//!   with the probe face or with a face that shares a vertex with it): the two "sides" are the
//!   same surface folded at a crease or micro-ridge, not opposite walls of a feature.
//!
//! A sub-threshold hit with no witness stays a thickness finding. The rule is a screening
//! classification, not a strength or printability statement.
use serde::Serialize;

pub const RULE: &str = "thickness below max_mm (far below any printable width) AND a witness on the exit face: coincident_sheet (exit face antiparallel to the probe face within sheet_max_angle_deg), self_contact (exit face on another shell) or fold (exit face in the probe face's two-ring vertex neighbourhood: the same surface folded at a crease). Unwitnessed sub-threshold hits stay findings.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Witness {
    CoincidentSheet,
    SelfContact,
    Fold,
}

impl Witness {
    pub fn name(self) -> &'static str {
        match self {
            Self::CoincidentSheet => "coincident_sheet",
            Self::SelfContact => "self_contact",
            Self::Fold => "fold",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ArtefactRule {
    /// Thickness below which a witnessed hit is an artefact (mm).
    pub max_mm: f64,
    /// Antiparallel tolerance for coincident sheets (degrees).
    pub sheet_max_angle_deg: f64,
}

impl ArtefactRule {
    pub fn validate(&self) -> Result<(), String> {
        if !(self.max_mm.is_finite() && self.max_mm >= 0.0) {
            return Err("artefact max_mm must be finite and nonnegative".into());
        }
        if !(self.sheet_max_angle_deg.is_finite() && (0.0..90.0).contains(&self.sheet_max_angle_deg)) {
            return Err("artefact sheet_max_angle_deg must lie in [0, 90)".into());
        }
        Ok(())
    }
    pub fn sheet_min_cos(&self) -> f64 {
        self.sheet_max_angle_deg.to_radians().cos()
    }
    pub fn describe(&self) -> serde_json::Value {
        serde_json::json!({"max_mm": self.max_mm, "sheet_max_angle_deg": self.sheet_max_angle_deg, "rule": RULE})
    }
}

/// Facts about one thickness probe's exit, gathered by the caller's own mesh structure.
#[derive(Clone, Copy, Debug)]
pub struct Exit {
    pub thickness_mm: f64,
    /// cos between the exit face normal and the inward probe direction (1 = antiparallel faces).
    pub opposing_cos: Option<f64>,
    /// The exit face is on a different shell than the probe face.
    pub other_shell: bool,
    /// The exit face lies in the probe face's two-ring vertex neighbourhood.
    pub in_two_ring: bool,
}

/// The witness that makes this probe an artefact, or None when it is a thickness measurement.
pub fn classify(exit: &Exit, rule: &ArtefactRule) -> Option<Witness> {
    if !(exit.thickness_mm.is_finite() && exit.thickness_mm < rule.max_mm) {
        return None;
    }
    if exit.opposing_cos.is_some_and(|c| c >= rule.sheet_min_cos()) {
        Some(Witness::CoincidentSheet)
    } else if exit.other_shell {
        Some(Witness::SelfContact)
    } else if exit.in_two_ring {
        Some(Witness::Fold)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE_005: ArtefactRule = ArtefactRule { max_mm: 0.05, sheet_max_angle_deg: 15.0 };

    fn exit(t: f64, cos: f64, other: bool, ring: bool) -> Exit {
        Exit { thickness_mm: t, opposing_cos: Some(cos), other_shell: other, in_two_ring: ring }
    }

    #[test]
    fn each_witness_below_the_floor_is_an_artefact() {
        assert_eq!(classify(&exit(0.002, 1.0, false, false), &RULE_005), Some(Witness::CoincidentSheet));
        assert_eq!(classify(&exit(0.002, 0.5, true, false), &RULE_005), Some(Witness::SelfContact));
        assert_eq!(classify(&exit(0.0024, 0.62, false, true), &RULE_005), Some(Witness::Fold));
    }

    #[test]
    fn real_walls_and_unwitnessed_hits_are_never_artefacts() {
        // A 0.3 mm fin: antiparallel and in a coarse mesh's two-ring, but printable-scale.
        assert_eq!(classify(&exit(0.3, 1.0, false, true), &RULE_005), None);
        // Exactly at the floor is not below it.
        assert_eq!(classify(&exit(0.05, 1.0, true, true), &RULE_005), None);
        // Sub-printable but no witness: stays a finding.
        assert_eq!(classify(&exit(0.01, 0.6, false, false), &RULE_005), None);
        // A non-finite thickness is not classified.
        assert_eq!(classify(&exit(f64::NAN, 1.0, true, true), &RULE_005), None);
        // A zero floor disables the classification entirely.
        let off = ArtefactRule { max_mm: 0.0, ..RULE_005 };
        assert_eq!(classify(&exit(0.0001, 1.0, true, true), &off), None);
    }

    #[test]
    fn the_sheet_angle_is_a_declared_tolerance() {
        let c20 = 20f64.to_radians().cos();
        assert_eq!(classify(&exit(0.01, c20, false, false), &RULE_005), None);
        let wide = ArtefactRule { sheet_max_angle_deg: 25.0, ..RULE_005 };
        assert_eq!(classify(&exit(0.01, c20, false, false), &wide), Some(Witness::CoincidentSheet));
        assert!(ArtefactRule { max_mm: -1.0, ..RULE_005 }.validate().is_err());
        assert!(ArtefactRule { sheet_max_angle_deg: 90.0, ..RULE_005 }.validate().is_err());
    }
}
