//! FM06 opening/boundary semantics through a capped cut, without blanket refusal.
//!
//! One narrow positive rule (Opus1 transaction review §3b). A declared opening or boundary
//! feature survives a cut when every one of its resolved members lies on an object OTHER than
//! the cut one, the closure is a cap with no snapped distance, every other object is
//! bit-exact in the candidate, and the actual parent passes all eight PerObject geometric
//! checks with self-intersections. The selected object then bounds a solid S; the kernel
//! accepts only simple, non-nested, positive section loops whose edges lie in parent faces, so
//! every cap lies inside S and the child object is a subset of S. No empty region of the parent,
//! including any opening's through-region, gains material.
//!
//! The result proves only that absence of added material relative to the checked parent. It
//! does not establish the opening's original validity or clearance, physical clearance, or zero
//! numerical error. Plinths, members on the selected object, unresolved features and an open or
//! invalid parent stay refused.
use super::check::{self, CheckName, CheckOptions, CheckStatus, ShellScope};
use super::feature::{FeatureDeclaration, Resolution, ResolvedFeature};
use super::intersection::{IntersectionPair, IntersectionScope};
use super::mesh::{Matrix4, ModelAsset, ModelError, ModelResult};
use super::operations::{Closure, CutParams, CutReport, Work};
use crate::manufacturing::Criterion;
use serde::Serialize;
use std::mem::size_of;

pub const CUT_SEMANTICS_SCHEMA: &str = "3dp/model-cut-semantics/1";

/// The check's own planning estimate per instanced face (`check::BYTES_PER_FACE`, private
/// there). It is admitted to the shared `Work` for the parent check's duration and handed to
/// the check as its byte limit, so the two gates agree.
const CHECK_BYTES_PER_FACE: u64 = 320;
/// Retained parent shell records; they are diagnostics only and never decide the outcome.
const MAX_SHELL_RECORDS: usize = 64;

const REQUIRED: [CheckName; 8] = [
    CheckName::DegenerateFaces,
    CheckName::DuplicateFaces,
    CheckName::BoundaryEdges,
    CheckName::NonmanifoldEdges,
    CheckName::NonmanifoldVertices,
    CheckName::WindingCoherence,
    CheckName::ShellOrientation,
    CheckName::Intersections,
];

const ESTABLISHES: &str = "the selected object's child lies inside the solid bounded by its checked parent, and every other object is bit-exact, so no empty region of the parent (including a declared opening's through-region) gains material";
const DOES_NOT_ESTABLISH: &[&str] = &[
    "the declared opening's original validity or clearance",
    "physical clearance, fit or printability",
    "zero numerical error: interpolated cut vertices carry floating-point rounding within their parent faces",
    "any semantics of features on the selected object",
];

/// Everything the rule reads. `resolved` is index-aligned with `declarations`, as
/// `feature::resolve_features` returns it; `candidate`, `params` and `report` are the actual
/// cut candidate and the kernel's parameters and report for `selected_object`.
#[derive(Clone, Copy)]
pub struct CutSemanticsInput<'a> {
    pub parent: &'a ModelAsset,
    pub declarations: &'a [FeatureDeclaration],
    pub resolved: &'a [ResolvedFeature],
    pub candidate: &'a ModelAsset,
    pub selected_object: usize,
    pub params: &'a CutParams,
    pub report: &'a CutReport,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ParentCheck {
    pub shell_scope: ShellScope,
    pub intersection_scope: IntersectionScope,
    pub checks: [CheckName; 8],
    pub faces: u64,
    pub closed_shells: u64,
    pub work_steps: u64,
}

/// Compact proof for the effect record: no face arrays.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CutSemanticsProof {
    pub schema: &'static str,
    pub rule: &'static str,
    pub selected_object: usize,
    /// Feature IDs whose opening/boundary semantics were carried by this rule.
    pub features: Vec<String>,
    pub closure: &'static str,
    pub loops: u64,
    pub max_snap_distance_mm: f64,
    pub parent_check: ParentCheck,
    pub establishes: &'static str,
    pub does_not_establish: &'static [&'static str],
}

fn error(code: &str, field: &str, message: String, exit: i32) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = "No revision was published. Opening/boundary semantics pass a cut only for a capped, unsnapped cut of a checked closed object that carries none of the feature's members; otherwise preserve the original feature intent and choose a different cut or an operation with an explicit clearance proof.".into();
    e
}
fn refuse(message: String) -> ModelError {
    error("edit_feature_unresolved", "features", message, 1)
}
fn budget(field: &str) -> ModelError {
    error(
        "edit_budget_exceeded",
        field,
        format!("Opening semantics proof exceeds {field}"),
        2,
    )
}

pub(crate) fn is_semantic(declaration: &FeatureDeclaration) -> bool {
    let kind = declaration.kind.as_deref().unwrap_or_default();
    kind.eq_ignore_ascii_case("opening")
        || kind.eq_ignore_ascii_case("boundary")
        || declaration
            .constraints
            .iter()
            .any(|constraint| matches!(&constraint.criterion, Criterion::PreserveOpening { .. }))
}

fn same_transform(a: &Matrix4, b: &Matrix4) -> bool {
    a.iter()
        .flatten()
        .zip(b.iter().flatten())
        .all(|(x, y)| x.to_bits() == y.to_bits())
}

/// `Ok(None)`: no declaration carries opening/boundary semantics, nothing is checked.
/// `Ok(Some(proof))`: every such declaration passes the rule above.
/// Refusals are `edit_feature_unresolved` (1) or `edit_preservation_violated` (1). A spent
/// budget is `edit_budget_exceeded` (2), cancellation 130. The parent check runs only when a
/// semantic declaration exists, after every cheaper condition has passed, within the shared
/// `Work` (remaining bytes, steps, deadline and cancellation).
pub fn prove_cut_semantics(
    input: &CutSemanticsInput<'_>,
    options: &CheckOptions,
    work: &mut Work,
) -> ModelResult<Option<CutSemanticsProof>> {
    let CutSemanticsInput {
        parent,
        declarations,
        resolved,
        candidate,
        selected_object,
        params,
        report,
    } = *input;
    work.check()?;

    // 1. Which declarations need the proof.
    let mut semantic = 0_usize;
    for declaration in declarations {
        work.step(1 + declaration.constraints.len() as u64)?;
        if is_semantic(declaration) {
            semantic += 1;
        }
    }
    if semantic == 0 {
        return Ok(None);
    }
    if selected_object >= parent.objects.len() {
        return Err(error(
            "edit_invalid",
            "selection",
            format!("selected object {selected_object} is not an object of the parent"),
            2,
        ));
    }
    if resolved.len() != declarations.len() {
        return Err(refuse(format!(
            "{} resolutions for {} declarations; opening semantics cannot be aligned",
            resolved.len(),
            declarations.len()
        )));
    }

    // 2. Every semantic member resolved, and none on the selected object.
    for (declaration, feature) in declarations.iter().zip(resolved) {
        if !is_semantic(declaration) {
            continue;
        }
        work.step(1)?;
        let id = &declaration.id;
        if feature.feature_id != *id {
            return Err(refuse(format!(
                "Feature {id} is not aligned with its resolution {}",
                feature.feature_id
            )));
        }
        let set = match &feature.status {
            Resolution::Resolved { set, .. } => set,
            Resolution::Unresolved { reason } => {
                return Err(refuse(format!(
                    "Feature {id} declares opening/boundary semantics and is unresolved: {reason}"
                )));
            }
        };
        let faces = set.faces(); // strictly increasing, object-major
        let Some(last) = faces.last() else {
            return Err(refuse(format!(
                "Feature {id} declares opening/boundary semantics but resolves to no member"
            )));
        };
        if last.object >= parent.objects.len() {
            return Err(refuse(format!(
                "Feature {id} names object {} outside the parent",
                last.object
            )));
        }
        let start = faces.partition_point(|face| face.object < selected_object);
        if faces
            .get(start)
            .is_some_and(|face| face.object == selected_object)
        {
            return Err(refuse(format!(
                "Feature {id} declares opening/boundary semantics with members on the cut object {selected_object}; no clearance or boundary proof is built for them"
            )));
        }
    }

    // 3. Closure removes material only, without snapped distance.
    match params.closure {
        Closure::Cap => {}
        Closure::Plinth { .. } => {
            return Err(refuse(
                "A plinth adds material that may reach a declared opening; opening/boundary semantics are not carried through it".into(),
            ));
        }
        Closure::Open => {
            return Err(refuse(
                "An open cut leaves no closed child; opening/boundary semantics are carried only through a cap".into(),
            ));
        }
    }
    if report.closure != "cap"
        || report.wall_faces != 0
        || report.bottom_faces != 0
        || report.plinth_vertices != 0
    {
        return Err(refuse(format!(
            "The cut report ({} closure, {} wall, {} bottom faces) is not a cap-only cut",
            report.closure, report.wall_faces, report.bottom_faces
        )));
    }
    if report.max_snap_distance_mm != 0.0 {
        return Err(refuse(format!(
            "Vertices were snapped up to {} mm onto the plane; a cap could then lie outside the parent solid",
            report.max_snap_distance_mm
        )));
    }
    work.step(report.loops.len() as u64)?;
    if let Some((index, lp)) = report
        .loops
        .iter()
        .enumerate()
        .find(|(_, lp)| !(lp.area_mm2.is_finite() && lp.area_mm2 > 0.0))
    {
        return Err(refuse(format!(
            "Section loop {index} has area {} mm2; only positive outer loops are capped inside the parent solid",
            lp.area_mm2
        )));
    }

    // 4. The candidate keeps the selected placement and every other object bit-exact.
    verify_other_objects(parent, candidate, selected_object, work)?;

    // 5. The actual parent bounds solids: all eight PerObject checks clear, self-pairs included.
    let parent_check = check_parent(parent, options, work)?;

    let mut features = work.vec::<String>(semantic)?;
    for declaration in declarations.iter().filter(|d| is_semantic(d)) {
        work.admit(declaration.id.len() as u64)?;
        features.push(declaration.id.clone());
    }
    Ok(Some(CutSemanticsProof {
        schema: CUT_SEMANTICS_SCHEMA,
        rule: "members_elsewhere_cap_subset_of_checked_parent",
        selected_object,
        features,
        closure: "cap",
        loops: report.loops.len() as u64,
        max_snap_distance_mm: report.max_snap_distance_mm,
        parent_check,
        establishes: ESTABLISHES,
        does_not_establish: DOES_NOT_ESTABLISH,
    }))
}

fn preservation(message: String) -> ModelError {
    error("edit_preservation_violated", "candidate", message, 1)
}

fn verify_other_objects(
    parent: &ModelAsset,
    candidate: &ModelAsset,
    selected: usize,
    work: &mut Work,
) -> ModelResult<()> {
    if candidate.objects.len() != parent.objects.len() {
        return Err(preservation(format!(
            "candidate has {} objects, parent {}",
            candidate.objects.len(),
            parent.objects.len()
        )));
    }
    work.step(parent.objects.len() as u64)?;
    if !same_transform(
        &candidate.objects[selected].transform,
        &parent.objects[selected].transform,
    ) {
        return Err(preservation(format!("object {selected} transform changed")));
    }
    // Candidate mesh index -> the parent mesh it was verified equal to; each pair once.
    let count = candidate.meshes.len();
    let mut verified = work.vec::<Option<usize>>(count)?;
    verified.resize(count, None);
    let result = (|| -> ModelResult<()> {
        for (index, (p, c)) in parent.objects.iter().zip(&candidate.objects).enumerate() {
            if index == selected {
                continue;
            }
            if !same_transform(&c.transform, &p.transform) {
                return Err(preservation(format!("object {index} transform changed")));
            }
            let (Some(pm), Some(cm)) = (parent.meshes.get(p.mesh), candidate.meshes.get(c.mesh))
            else {
                return Err(preservation(format!(
                    "object {index} mesh index is invalid"
                )));
            };
            if verified[c.mesh] == Some(p.mesh) {
                continue;
            }
            work.step((pm.positions.len() + pm.triangles.len()) as u64)?;
            let same = pm.triangles == cm.triangles
                && pm.positions.len() == cm.positions.len()
                && pm
                    .positions
                    .iter()
                    .flatten()
                    .zip(cm.positions.iter().flatten())
                    .all(|(a, b)| a.to_bits() == b.to_bits());
            if !same {
                return Err(preservation(format!(
                    "object {index} geometry differs from the parent"
                )));
            }
            verified[c.mesh] = Some(p.mesh);
        }
        Ok(())
    })();
    drop(verified);
    work.release((count * size_of::<Option<usize>>()) as u64);
    result
}

fn check_parent(
    parent: &ModelAsset,
    options: &CheckOptions,
    work: &mut Work,
) -> ModelResult<ParentCheck> {
    work.check()?;
    work.step(parent.objects.len() as u64)?;
    let faces = parent
        .objects
        .iter()
        .map(|o| {
            parent
                .meshes
                .get(o.mesh)
                .map_or(0, |m| m.triangles.len() as u64)
        })
        .try_fold(0_u64, u64::checked_add)
        .ok_or_else(|| budget("max_bytes"))?;
    let mut intersections = options.intersections.clone().unwrap_or_default();
    intersections.scope = IntersectionScope::WithinObjects;
    intersections.max_examples = intersections
        .max_examples
        .min(options.limits.max_examples.min(work.limits().max_examples));
    // Use the default-or-larger BVH leaf for this derived parent proof. Its index
    // fits the per-face estimate; smaller leaves need a different node allowance.
    // This changes traversal layout only, not the contact tolerance or scope.
    intersections.limits.leaf_size = intersections
        .limits
        .leaf_size
        .max(super::spatial::SpatialLimits::default().leaf_size);
    let pair_bytes = (intersections.max_examples as u64)
        .checked_mul(size_of::<IntersectionPair>() as u64 + 256)
        .and_then(|n| n.checked_add(64 * size_of::<usize>() as u64))
        .ok_or_else(|| budget("max_bytes"))?;
    let estimate = faces
        .checked_mul(CHECK_BYTES_PER_FACE)
        .and_then(|n| n.checked_add(pair_bytes))
        .ok_or_else(|| budget("max_bytes"))?;
    if estimate > options.limits.max_bytes {
        return Err(budget("check.limits.max_bytes"));
    }
    let steps = work.limits().max_work_steps.saturating_sub(work.steps());
    if steps == 0 {
        return Err(budget("max_work_steps"));
    }
    let mut opts = options.clone();
    opts.scope = ShellScope::PerObject;
    opts.intersections = Some(intersections);
    opts.limits.max_bytes = estimate;
    opts.limits.max_elapsed_ms = opts.limits.max_elapsed_ms.min(work.remaining_ms());
    opts.limits.cancellation = work
        .limits()
        .cancellation
        .clone()
        .or_else(|| options.limits.cancellation.clone());
    opts.limits.max_examples = opts.limits.max_examples.min(work.limits().max_examples);
    opts.limits.max_shell_records = opts.limits.max_shell_records.min(MAX_SHELL_RECORDS);

    work.admit(estimate)?;
    let (result, consumed) = check::check_asset_observed(parent, &opts, steps);
    work.release(estimate);
    work.step(consumed.total_steps())?;
    // Interruption and deadline outrank a partial report.
    work.check()?;
    if consumed.aggregate_exhausted {
        return Err(budget("max_work_steps"));
    }
    let report = result?;
    if report.scope != ShellScope::PerObject {
        return Err(refuse(format!(
            "Parent check ran with {:?} scope, not per_object",
            report.scope
        )));
    }
    for name in REQUIRED {
        let Some(section) = report.section(name) else {
            return Err(refuse(format!("Parent check {name:?} is absent")));
        };
        if section.status == CheckStatus::Unchecked {
            return Err(error(
                "edit_postcondition_unchecked",
                "require.options",
                format!(
                    "Parent {name:?} check is {:?}: {}. Opening preservation is unproven by this section; other check sections may contain geometric findings.",
                    section.status,
                    section.reason.as_deref().unwrap_or("check incomplete")
                ),
                1,
            ));
        }
        if section.status != CheckStatus::Completed
            || section.findings != 0
            || section.inconclusive != 0
        {
            return Err(refuse(format!(
                "The cut object's parent is not a checked closed solid: parent {name:?} is {:?} with {} findings and {} inconclusive cases{}. A cap could fill a region that was empty.",
                section.status,
                section.findings,
                section.inconclusive,
                section
                    .reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default()
            )));
        }
    }
    Ok(ParentCheck {
        shell_scope: ShellScope::PerObject,
        intersection_scope: IntersectionScope::WithinObjects,
        checks: REQUIRED,
        faces,
        closed_shells: report.inventory.closed_shells,
        work_steps: consumed.total_steps(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::check::check_asset;
    use crate::modeller::feature::CarrySource;
    use crate::modeller::mesh::{IDENTITY, Mesh};
    use crate::modeller::operations::fixtures::{asset, mesh};
    use crate::modeller::operations::{CutPlane, EditLimits, GeneratedStyle, KeepSide, cut_mesh};
    use crate::modeller::select::FaceSet;
    use crate::modeller::spatial::FaceRef;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    /// Unit cube, 8 shared vertices (x = bit 0, y = bit 1, z = bit 2), 12 outward faces.
    /// Faces 0 and 1 are the bottom (z = 0).
    fn cube(id: &str) -> Mesh {
        let positions = (0..8)
            .map(|i| [(i & 1) as f64, ((i >> 1) & 1) as f64, ((i >> 2) & 1) as f64])
            .collect();
        let triangles = vec![
            [0, 2, 1],
            [1, 2, 3], // bottom, -z
            [4, 5, 6],
            [5, 7, 6], // top, +z
            [0, 1, 5],
            [0, 5, 4], // y = 0, -y
            [2, 6, 7],
            [2, 7, 3], // y = 1, +y
            [0, 4, 6],
            [0, 6, 2], // x = 0, -x
            [1, 3, 7],
            [1, 7, 5], // x = 1, +x
        ];
        mesh(id, positions, triangles)
    }
    /// The cube without its bottom: an open-bottom, zero-thickness cup.
    fn cup() -> Mesh {
        let mut m = cube("cup");
        m.triangles = m.triangles[2..].to_vec();
        m.face_materials = m.face_materials[2..].to_vec();
        m
    }
    /// Square bipyramid: apexes z = 0 (vertex 0) and z = 1 (vertex 1), ring z = 0.5.
    fn bipyramid() -> Mesh {
        let positions = vec![
            [0., 0., 0.],
            [0., 0., 1.],
            [1., 0., 0.5],
            [0., 1., 0.5],
            [-1., 0., 0.5],
            [0., -1., 0.5],
        ];
        let mut triangles = Vec::new();
        for i in 0..4_u32 {
            let (a, b) = (2 + i, 2 + (i + 1) % 4);
            triangles.push([1, a, b]); // upper, outward
            triangles.push([0, b, a]); // lower, outward
        }
        mesh("bipyramid", positions, triangles)
    }
    fn translate(x: f64) -> Matrix4 {
        let mut t = IDENTITY;
        t[0][3] = x;
        t
    }
    /// Object 0 is cut; object 1 is a cube 3 mm away that carries the opening.
    fn document(selected: Mesh) -> ModelAsset {
        asset(
            vec![selected, cube("other")],
            &[(0, IDENTITY), (1, translate(3.0))],
        )
    }
    fn declaration(id: &str, kind: Option<&str>) -> FeatureDeclaration {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "selections": [], "carry": [], "protect": false, "kind": kind
        }))
        .unwrap()
    }
    fn on(parent: &ModelAsset, id: &str, object: usize, faces: &[usize]) -> ResolvedFeature {
        let mesh = parent.objects[object].mesh;
        let refs = faces
            .iter()
            .map(|&face| FaceRef { object, mesh, face })
            .collect();
        ResolvedFeature {
            feature_id: id.into(),
            name: id.into(),
            protect: false,
            status: Resolution::Resolved {
                set: FaceSet::from_sorted_unique(parent, refs).unwrap(),
                source: CarrySource::DeclaredSelections { selections: vec![] },
            },
        }
    }
    fn params(z: f64, keep: KeepSide, closure: Closure, snap: f64) -> CutParams {
        CutParams {
            plane: CutPlane {
                point_mm: [0.0, 0.0, z],
                normal: [0.0, 0.0, 1.0],
            },
            keep,
            snap_tolerance_mm: snap,
            closure,
            style: GeneratedStyle {
                material: None,
                colour: None,
            },
            max_loop_vertices: 4096,
            max_miter_ratio: 4.0,
        }
    }
    /// The actual kernel on object 0, whose mesh is unshared: the candidate replaces its slot.
    fn cut(parent: &ModelAsset, p: &CutParams) -> (ModelAsset, CutReport) {
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let object = &parent.objects[0];
        let result = cut_mesh(
            &parent.meshes[object.mesh],
            &object.transform,
            parent.materials.len(),
            p,
            &mut work,
        )
        .unwrap();
        let mut candidate = parent.clone();
        candidate.meshes[object.mesh] = result.mesh;
        (candidate, result.report)
    }
    fn all_clear(asset: &ModelAsset) -> bool {
        let report = check_asset(asset, &CheckOptions::default()).unwrap();
        REQUIRED.iter().all(|&name| {
            report.section(name).is_some_and(|s| {
                s.status == CheckStatus::Completed && s.findings == 0 && s.inconclusive == 0
            })
        })
    }
    fn prove_with(
        limits: &EditLimits,
        parent: &ModelAsset,
        declarations: &[FeatureDeclaration],
        resolved: &[ResolvedFeature],
        candidate: &ModelAsset,
        p: &CutParams,
        report: &CutReport,
    ) -> ModelResult<Option<CutSemanticsProof>> {
        let mut work = Work::new(limits).unwrap();
        let input = CutSemanticsInput {
            parent,
            declarations,
            resolved,
            candidate,
            selected_object: 0,
            params: p,
            report,
        };
        prove_cut_semantics(&input, &CheckOptions::default(), &mut work)
    }
    fn prove(
        parent: &ModelAsset,
        declarations: &[FeatureDeclaration],
        resolved: &[ResolvedFeature],
        candidate: &ModelAsset,
        p: &CutParams,
        report: &CutReport,
    ) -> ModelResult<Option<CutSemanticsProof>> {
        prove_with(
            &EditLimits::default(),
            parent,
            declarations,
            resolved,
            candidate,
            p,
            report,
        )
    }
    fn refused(result: ModelResult<Option<CutSemanticsProof>>, code: &str, text: &str) {
        let e = result.unwrap_err();
        assert_eq!(e.code, code, "{}", e.message);
        assert_eq!(e.exit_code, 1);
        assert!(e.message.contains(text), "{}", e.message);
    }

    #[test]
    fn capped_cube_carries_an_opening_on_another_object() {
        let parent = document(cube("a"));
        let decls = [
            declaration("plain", None),
            declaration("slot", Some("opening")),
            declaration("edge", Some("Boundary")),
        ];
        let resolved = [
            on(&parent, "plain", 0, &[0, 1]), // not semantic: may sit on the cut object
            on(&parent, "slot", 1, &[4, 5]),
            on(&parent, "edge", 1, &[2]),
        ];
        let p = params(0.5, KeepSide::Negative, Closure::Cap, 0.0);
        let (candidate, report) = cut(&parent, &p);
        assert!(all_clear(&candidate));
        let proof = prove(&parent, &decls, &resolved, &candidate, &p, &report)
            .unwrap()
            .expect("semantic features need a proof");
        assert_eq!(proof.features, ["slot", "edge"]);
        assert_eq!(proof.selected_object, 0);
        assert_eq!(proof.closure, "cap");
        assert_eq!(proof.loops, 1);
        assert_eq!(proof.max_snap_distance_mm, 0.0);
        assert_eq!(proof.parent_check.faces, 24);
        assert_eq!(proof.parent_check.closed_shells, 2);
        assert!(proof.parent_check.work_steps > 0);
        assert_eq!(proof.parent_check.shell_scope, ShellScope::PerObject);
        assert_eq!(
            proof.parent_check.intersection_scope,
            IntersectionScope::WithinObjects
        );
        let json = serde_json::to_value(&proof).unwrap();
        assert_eq!(json["schema"], CUT_SEMANTICS_SCHEMA);
        assert!(json.get("faces").is_none()); // compact: no face arrays
    }

    #[test]
    fn exact_on_plane_vertices_are_not_a_snap() {
        let parent = document(bipyramid());
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 1, &[3])];
        let p = params(0.5, KeepSide::Positive, Closure::Cap, 0.0);
        let (candidate, report) = cut(&parent, &p);
        assert_eq!(report.snapped_vertices, 4);
        assert_eq!(report.max_snap_distance_mm, 0.0);
        assert!(all_clear(&candidate));
        assert!(
            prove(&parent, &decls, &resolved, &candidate, &p, &report)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn no_semantic_declaration_runs_no_parent_check() {
        let parent = document(cup()); // an open parent is irrelevant without semantics
        let decls = [declaration("plain", None)];
        let resolved = [on(&parent, "plain", 1, &[0])];
        let p = params(0.5, KeepSide::Positive, Closure::Cap, 0.0);
        let (candidate, report) = cut(&parent, &p);
        let mut work = Work::new(&EditLimits::default()).unwrap();
        let input = CutSemanticsInput {
            parent: &parent,
            declarations: &decls,
            resolved: &resolved,
            candidate: &candidate,
            selected_object: 0,
            params: &p,
            report: &report,
        };
        assert_eq!(
            prove_cut_semantics(&input, &CheckOptions::default(), &mut work).unwrap(),
            None
        );
        assert_eq!(work.steps(), 1);
        assert_eq!(work.resident_bytes(), 0);
    }

    #[test]
    fn open_cup_parent_refuses_although_the_capped_child_is_closed() {
        let parent = document(cup());
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 1, &[4])];
        let p = params(0.5, KeepSide::Positive, Closure::Cap, 0.0);
        let (candidate, report) = cut(&parent, &p);
        assert_eq!(report.loops.len(), 1);
        // The cap fills the cup's former cavity, and the child passes every check.
        assert!(all_clear(&candidate));
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_feature_unresolved",
            "BoundaryEdges",
        );
    }

    #[test]
    fn snapped_cap_refuses() {
        let parent = document(bipyramid());
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 1, &[3])];
        let p = params(0.5 + 1e-7, KeepSide::Positive, Closure::Cap, 1e-6);
        let (candidate, report) = cut(&parent, &p);
        assert_eq!(report.snapped_vertices, 4);
        assert!(report.max_snap_distance_mm > 0.0);
        assert!(all_clear(&candidate));
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_feature_unresolved",
            "snapped",
        );
    }

    #[test]
    fn plinth_and_open_closures_refuse() {
        let parent = document(cube("a"));
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 1, &[4])];
        let plinth = params(
            0.5,
            KeepSide::Positive,
            Closure::Plinth {
                height_mm: 0.25,
                footprint_offset_mm: 0.1,
            },
            0.0,
        );
        let (candidate, report) = cut(&parent, &plinth);
        refused(
            prove(&parent, &decls, &resolved, &candidate, &plinth, &report),
            "edit_feature_unresolved",
            "plinth",
        );
        let open = params(0.5, KeepSide::Positive, Closure::Open, 0.0);
        let (candidate, report) = cut(&parent, &open);
        refused(
            prove(&parent, &decls, &resolved, &candidate, &open, &report),
            "edit_feature_unresolved",
            "open cut",
        );
    }

    #[test]
    fn selected_object_members_and_unresolved_features_refuse() {
        let parent = document(cube("a"));
        let p = params(0.5, KeepSide::Negative, Closure::Cap, 0.0);
        let (candidate, report) = cut(&parent, &p);
        // Members on the cut object, even unchanged ones (the top), still need a semantic proof.
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 0, &[0])];
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_feature_unresolved",
            "members on the cut object 0",
        );
        let resolved = [ResolvedFeature {
            feature_id: "slot".into(),
            name: "slot".into(),
            protect: false,
            status: Resolution::Unresolved {
                reason: "removed".into(),
            },
        }];
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_feature_unresolved",
            "unresolved",
        );
        let resolved = [on(&parent, "other", 1, &[4])];
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_feature_unresolved",
            "not aligned",
        );
    }

    #[test]
    fn a_changed_other_object_refuses() {
        let parent = document(cube("a"));
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 1, &[4])];
        let p = params(0.5, KeepSide::Negative, Closure::Cap, 0.0);
        let (mut candidate, report) = cut(&parent, &p);
        candidate.meshes[1].positions[7][2] = 1.5;
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_preservation_violated",
            "object 1 geometry",
        );
        let (mut candidate, report) = cut(&parent, &p);
        candidate.objects[1].transform[0][3] = 0.5;
        refused(
            prove(&parent, &decls, &resolved, &candidate, &p, &report),
            "edit_preservation_violated",
            "object 1 transform",
        );
    }

    #[test]
    fn parent_check_is_bounded_by_the_shared_work() {
        let parent = document(cube("a"));
        let decls = [declaration("slot", Some("opening"))];
        let resolved = [on(&parent, "slot", 1, &[4])];
        let p = params(0.5, KeepSide::Negative, Closure::Cap, 0.0);
        let (candidate, report) = cut(&parent, &p);
        let few_steps = EditLimits {
            max_work_steps: 64,
            ..EditLimits::default()
        };
        let e = prove_with(
            &few_steps, &parent, &decls, &resolved, &candidate, &p, &report,
        )
        .unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_budget_exceeded", 2));
        let few_bytes = EditLimits {
            max_bytes: 24 * CHECK_BYTES_PER_FACE - 1,
            ..EditLimits::default()
        };
        let e = prove_with(
            &few_bytes, &parent, &decls, &resolved, &candidate, &p, &report,
        )
        .unwrap_err();
        assert_eq!((e.code.as_str(), e.exit_code), ("edit_budget_exceeded", 2));
        let cancel = Arc::new(AtomicBool::new(false));
        let cancelled = EditLimits {
            cancellation: Some(cancel.clone()),
            ..EditLimits::default()
        };
        let mut work = Work::new(&cancelled).unwrap();
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let input = CutSemanticsInput {
            parent: &parent,
            declarations: &decls,
            resolved: &resolved,
            candidate: &candidate,
            selected_object: 0,
            params: &p,
            report: &report,
        };
        let e = prove_cut_semantics(&input, &CheckOptions::default(), &mut work).unwrap_err();
        assert_eq!(e.exit_code, 130);
    }
}
