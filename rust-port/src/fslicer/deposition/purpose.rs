//! Producer-declared path purpose. The wall and fill producers that generated
//! a path declare its role (wall offset level, fill kind, bridge row or
//! junction) together with the recipe they ran and the hash of their product.
//! The binding is checked structurally against the intent it is attached to
//! (every attributed path exists and hashes to its attribution, every recipe
//! claims a path, no path is claimed twice); walls and fills are not generated
//! a second time to prove it. Purpose never proves coverage, foundations or
//! printing.
use super::*;
use crate::{fill, planar as p, walls};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum NativePathPurpose {
    Wall { offset_index: u32 },
    Fill { kind: fill::FillKind },
    AnchoredBridge,
    SupportedJunction,
}
impl NativePathPurpose {
    /// Process role for a purpose validated by the replay below. Offset zero
    /// includes exterior AND hole boundaries, matching external-perimeter
    /// semantics. Fill roles require complete source-stack exposure replay;
    /// constructing this enum alone is not a qualification. Sparse infill is
    /// a density role and does not assert non-exposure: a zero-shell policy can
    /// intentionally leave an exposed region in the classified sparse domain.
    pub fn engine_role(&self) -> Option<&'static str> {
        match self {
            Self::Wall { offset_index: 0 } => Some("Outer wall"),
            Self::Wall { .. } => Some("Inner wall"),
            Self::Fill {
                kind: fill::FillKind::Sparse { .. },
            } => Some("Sparse infill"),
            Self::Fill {
                kind: fill::FillKind::InternalSolid,
            } => Some("Internal solid infill"),
            Self::Fill {
                kind: fill::FillKind::Top,
            } => Some("Top surface"),
            Self::Fill {
                kind: fill::FillKind::Bottom,
            } => Some("Bottom surface"),
            Self::AnchoredBridge | Self::SupportedJunction => Some("Bridge"),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePurposeAttribution {
    pub purpose: NativePathPurpose,
    pub path_sha256: String,
    pub generation_sha256: String,
    pub result_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Product {
    Walls,
    BridgeWalls {
        foundation: fill::BridgeFoundation,
    },
    Fill {
        target: p::PolygonSet,
        kind: fill::FillKind,
        policy: fill::FillPolicy,
        shell_policy: fill::ShellPolicy,
        /// Fill the classified sparse interior solid. This cannot admit an
        /// exposed top/bottom target as internal material.
        solid_interior: bool,
        /// Source-verified regular-height/noninitial sparse flow reference.
        #[serde(default)]
        profile_sparse_lattice: bool,
        /// Source-regenerated adjacent sparse product and both phase choices.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prior_aligned_sparse: Option<fill::PriorAlignedSparse>,
        /// Exact source-replayed J0 generation required for this backed top fill.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        junction_backing_generation: Option<String>,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeGenerationRecipe {
    pub object_id: String,
    pub layer_index: u32,
    #[serde(default)]
    pub section_policy: p::SectionPolicy,
    #[serde(default)]
    pub fill_path_policy: fill::FillPathPolicy,
    pub wall_policy: walls::WallPolicy,
    product: Product,
}
impl NativeGenerationRecipe {
    pub fn walls(object_id: String, layer_index: u32, policy: &walls::WallPolicy) -> Self {
        Self {
            object_id,
            layer_index,
            section_policy: p::SectionPolicy::Profile,
            fill_path_policy: fill::FillPathPolicy::Original,
            wall_policy: policy.clone(),
            product: Product::Walls,
        }
    }
    pub fn bridge_walls(
        object_id: String,
        layer_index: u32,
        policy: &walls::WallPolicy,
        foundation: &fill::BridgeFoundation,
    ) -> Self {
        Self {
            object_id,
            layer_index,
            section_policy: p::SectionPolicy::Profile,
            fill_path_policy: fill::FillPathPolicy::Original,
            wall_policy: policy.clone(),
            product: Product::BridgeWalls {
                foundation: foundation.clone(),
            },
        }
    }
    /// Bind the exact shell policy used to classify the entire source object.
    /// `solid_interior` declares density in the classified interior.
    pub fn fill(
        object_id: String,
        layer_index: u32,
        wall: &walls::WallPolicy,
        target: p::PolygonSet,
        kind: fill::FillKind,
        policy: &fill::FillPolicy,
        shell_policy: &fill::ShellPolicy,
        solid_interior: bool,
    ) -> Self {
        Self {
            object_id,
            layer_index,
            section_policy: p::SectionPolicy::Profile,
            fill_path_policy: fill::FillPathPolicy::Original,
            wall_policy: wall.clone(),
            product: Product::Fill {
                target,
                kind,
                policy: policy.clone(),
                shell_policy: shell_policy.clone(),
                solid_interior,
                profile_sparse_lattice: false,
                prior_aligned_sparse: None,
                junction_backing_generation: None,
            },
        }
    }
    /// Record that the regular-height profile sparse lattice was used.
    pub fn with_profile_sparse_lattice(mut self) -> Result<Self, DepositionFailure> {
        match &mut self.product {
            Product::Fill {
                kind: fill::FillKind::Sparse { .. },
                profile_sparse_lattice,
                ..
            } => {
                *profile_sparse_lattice = true;
                Ok(self)
            }
            _ => Err(fail(
                "purpose_policy",
                "Profile sparse lattice applies only to sparse fill.",
            )),
        }
    }
    pub fn with_prior_aligned_sparse(
        mut self,
        evidence: &fill::PriorAlignedSparse,
        requested: &fill::FillPolicy,
    ) -> Result<Self, DepositionFailure> {
        match &mut self.product {
            Product::Fill {
                kind: fill::FillKind::Sparse { fraction },
                policy,
                profile_sparse_lattice: true,
                prior_aligned_sparse,
                junction_backing_generation: None,
                ..
            } if prior_aligned_sparse.is_none()
                && *fraction == evidence.requested_reference_fraction
                && policy.axis == evidence.selected_axis
                && policy.phase_mm == evidence.selected_phase_mm
                && requested.axis == evidence.original_axis
                && requested.phase_mm == evidence.original_phase_mm =>
            {
                *prior_aligned_sparse = Some(evidence.clone());
                Ok(self)
            }
            _ => Err(fail(
                "sparse_prior_scope",
                "Prior-aligned sparse recipe needs its exact requested and selected policy",
            )),
        }
    }
    pub fn with_junction_backing_generation(
        mut self,
        generation: &str,
    ) -> Result<Self, DepositionFailure> {
        match &mut self.product {
            Product::Fill {
                kind: fill::FillKind::Top,
                profile_sparse_lattice: false,
                junction_backing_generation,
                ..
            } if !generation.is_empty() => {
                *junction_backing_generation = Some(generation.to_owned());
                Ok(self)
            }
            _ => Err(fail(
                "fill_backing",
                "Only a complete top-fill recipe can bind a J0 junction",
            )),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePurposeBinding {
    pub implementation_sha256: String,
    pub frozen_plan_sha256: String,
    pub recipes: Vec<NativeGenerationRecipe>,
    pub paths: BTreeMap<String, NativePurposeAttribution>,
}

/// One producer's declaration for one generated path: which recipe made it,
/// the path exactly as the producer emitted it, what it is for, and the hash
/// of the product it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct DeclaredPurpose<'a> {
    /// Index into the recipe slice handed to `with_purposes`.
    pub recipe: usize,
    /// The producer's own path; the intent must carry exactly this path.
    pub path: &'a NativePath,
    pub purpose: NativePathPurpose,
    /// Canonical hash of the producer's whole product (layer walls, fill
    /// result, or the bridge generation) so a consumer can tell which retained
    /// product a path belongs to.
    pub result_sha256: String,
}

impl DepositionPlan {
    /// Attach producer-declared purposes for paths already present in this
    /// intent. Paths no declaration covers remain unknown to role consumers.
    /// The plan is validated structurally first; every declared path must be
    /// carried by the intent unchanged. Nothing is regenerated.
    pub fn with_purposes(
        mut self,
        recipes: &[NativeGenerationRecipe],
        declared: &[DeclaredPurpose<'_>],
        limits: &Limits,
        budget: &mut p::WorkBudget,
    ) -> Result<Self, DepositionFailure> {
        self.validate_with_budget(limits, budget)?;
        if recipes.is_empty() || recipes.len() > limits.max_events {
            return Err(fail(
                "purpose_recipe",
                "Purpose recipes are empty or exceed the event bound.",
            ));
        }
        if declared.len() > limits.max_events {
            return Err(fail(
                "purpose_recipe",
                "Declared purposes exceed the event bound.",
            ));
        }
        let generations = recipes
            .iter()
            .map(|recipe| hash_of(recipe))
            .collect::<Result<Vec<_>, _>>()?;
        let mut claimed = vec![false; recipes.len()];
        let mut paths = BTreeMap::new();
        for item in declared {
            budget.checkpoint().map_err(convert)?;
            let id = &item.path.id;
            let generation = generations.get(item.recipe).ok_or_else(|| {
                fail(
                    "purpose_recipe",
                    format!("Path {id} names an absent recipe."),
                )
            })?;
            let path = self.paths.get(id).ok_or_else(|| {
                fail(
                    "purpose_path_missing",
                    format!("Declared path {id} is absent from the intent."),
                )
            })?;
            if path != item.path {
                return Err(fail(
                    "purpose_path_mismatch",
                    format!("Path {id} differs from the path its producer generated."),
                ));
            }
            let attribution = NativePurposeAttribution {
                purpose: item.purpose.clone(),
                path_sha256: hash_of(path)?,
                generation_sha256: generation.clone(),
                result_sha256: item.result_sha256.clone(),
            };
            if paths.insert(id.clone(), attribution).is_some() {
                return Err(fail(
                    "purpose_duplicate",
                    format!("Two declarations claim the path {id}."),
                ));
            }
            claimed[item.recipe] = true;
        }
        if let Some(index) = claimed.iter().position(|claimed| !claimed) {
            return Err(fail(
                "purpose_empty",
                format!(
                    "Recipe {index} ({} layer {}) declares no path in this intent.",
                    recipes[index].object_id, recipes[index].layer_index
                ),
            ));
        }
        let binding = NativePurposeBinding {
            implementation_sha256: implementation(),
            frozen_plan_sha256: hash_of(&self.manufacturing)?,
            recipes: recipes.to_vec(),
            paths,
        };
        self.purposes = Some(binding);
        self.sha256 = self.bounded_content_hash(budget)?;
        Ok(self)
    }
}

/// Structural check of an attached binding against its plan: the binding names
/// this plan's frozen source, every attributed path exists in the plan and
/// still hashes to its attribution, every recipe is claimed by at least one
/// path, and (when `complete`) every plan path carries an attribution.
pub(super) fn verify_structure(
    plan: &DepositionPlan,
    binding: &NativePurposeBinding,
    limits: &Limits,
    budget: &mut p::WorkBudget,
    complete: bool,
) -> Result<(), DepositionFailure> {
    budget.checkpoint().map_err(convert)?;
    if binding.recipes.is_empty()
        || binding.recipes.len() > limits.max_events
        || binding.paths.len() > limits.max_events
    {
        return Err(fail(
            "purpose_recipe",
            "Purpose recipes are empty or exceed the event bound.",
        ));
    }
    if binding.frozen_plan_sha256 != hash_of(&plan.manufacturing)? {
        return Err(fail(
            "purpose_mismatch",
            "Purpose binding names a different frozen source.",
        ));
    }
    let generations = binding
        .recipes
        .iter()
        .map(hash_of)
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut claimed = BTreeSet::new();
    for (id, attribution) in &binding.paths {
        budget.checkpoint().map_err(convert)?;
        let path = plan.paths.get(id).ok_or_else(|| {
            fail(
                "purpose_path_missing",
                format!("Attributed path {id} is absent from the intent."),
            )
        })?;
        if attribution.path_sha256 != hash_of(path)? {
            return Err(fail(
                "purpose_path_mismatch",
                format!("Path {id} differs from the geometry its purpose was declared for."),
            ));
        }
        if !generations.contains(&attribution.generation_sha256) {
            return Err(fail(
                "purpose_generation_mismatch",
                format!("Path {id} names a recipe this binding does not carry."),
            ));
        }
        claimed.insert(attribution.generation_sha256.as_str());
    }
    if let Some(index) = binding
        .recipes
        .iter()
        .position(|recipe| {
            hash_of(recipe).is_ok_and(|generation| !claimed.contains(generation.as_str()))
        })
    {
        return Err(fail(
            "purpose_empty",
            format!(
                "Recipe {index} ({} layer {}) declares no path in this intent.",
                binding.recipes[index].object_id, binding.recipes[index].layer_index
            ),
        ));
    }
    if complete && binding.paths.len() != plan.paths.len() {
        return Err(fail(
            "plate_purpose",
            "Every path of a whole-source intent must carry its producer's purpose.",
        ));
    }
    Ok(())
}

fn convert(e: p::PlanarError) -> DepositionFailure {
    fail(&e.code, e.message)
}
fn hash_of(value: &impl Serialize) -> Result<String, DepositionFailure> {
    manufacturing_request::canonical_hash(value).map_err(|e| fail(&e.code, e.message))
}

pub(super) fn has_bridge_recipes(recipes: &[NativeGenerationRecipe]) -> bool {
    recipes
        .iter()
        .any(|recipe| matches!(&recipe.product, Product::BridgeWalls { .. }))
}
