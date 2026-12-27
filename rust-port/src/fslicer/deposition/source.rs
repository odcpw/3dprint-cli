//! Explicit source dispatch. A plate has no singular request, object or target.
use super::*;
use crate::{manufacturing as m, native_plate, planar as p};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NativeManufacturingSource {
    // Preserve the exact existing FrozenPlan serialization and hashes.
    Single(m::FrozenPlan),
    Plate(native_plate::FrozenPlate),
}
#[derive(Clone, Copy)]
pub struct NativeProfiles<'a> {
    pub machine: &'a m::ProfileIdentity,
    pub material: &'a m::ProfileIdentity,
    pub process: &'a m::ProfileIdentity,
    pub layer_policy: Option<&'a m::ProfileLayerPolicy>,
}
impl From<m::FrozenPlan> for NativeManufacturingSource {
    fn from(p: m::FrozenPlan) -> Self {
        Self::Single(p)
    }
}
impl PartialEq<m::FrozenPlan> for NativeManufacturingSource {
    fn eq(&self, p: &m::FrozenPlan) -> bool {
        matches!(self,Self::Single(s) if s==p)
    }
}
impl PartialEq<NativeManufacturingSource> for m::FrozenPlan {
    fn eq(&self, p: &NativeManufacturingSource) -> bool {
        p == self
    }
}
impl NativeManufacturingSource {
    pub fn single(&self) -> Result<&m::FrozenPlan, DepositionFailure> {
        match self {
            Self::Single(s) => Ok(s),
            Self::Plate(_) => Err(fail(
                "unsupported_plate_scope",
                "This consumer requires a single finished source; plate proofs cannot be substituted",
            )),
        }
    }
    pub fn resources(&self) -> &m::ResourceBudget {
        match self {
            Self::Single(s) => &s.request().declaration().resources,
            Self::Plate(p) => &p.request().resources,
        }
    }
    pub fn request_sha256(&self) -> &str {
        match self {
            Self::Single(s) => s.request_sha256(),
            Self::Plate(p) => p.request_sha256(),
        }
    }
    pub fn candidate_sha256(&self) -> &str {
        match self {
            Self::Single(s) => s.candidate_sha256(),
            Self::Plate(p) => p.candidate_sha256(),
        }
    }
    pub fn profiles(&self) -> Result<NativeProfiles<'_>, DepositionFailure> {
        match self {
            Self::Single(s) => {
                let r = s.request().declaration();
                Ok(NativeProfiles {
                    machine: &r.machine,
                    material: &r.material,
                    process: &r.process,
                    layer_policy: r.layer_policy.as_ref(),
                })
            }
            Self::Plate(p) => p.profiles(),
        }
    }
    pub(crate) fn verify_with_budget(
        &self,
        b: &mut p::WorkBudget,
    ) -> Result<(), DepositionFailure> {
        match self {
            Self::Single(s) => m::validation_reads::with_budget(
                s.request().declaration().resources.max_input_bytes,
                b,
                |b| {
                    m::validation_reads::source_stage(s, b, || {
                        s.verify().map_err(|e| p::error(&e.code, e.message))
                    })
                },
            )
            .map_err(|e| fail(&e.code, e.message)),
            Self::Plate(s) => {
                native_plate::verify_plate(s, b).map_err(|e| fail(&e.code, e.message))
            }
        }
    }
    pub(crate) fn verify(&self) -> Result<(), DepositionFailure> {
        let mut b = p::WorkBudget::new(self.resources()).map_err(|e| fail(&e.code, e.message))?;
        self.verify_with_budget(&mut b)
    }
}
