//! FM03: re-express declared features on an edited candidate by DIRECT face correspondence.
//! Pure planning runs outside `.model.lock` on the actual parent/child assets and the edit's
//! face mapping; persistence only writes content-addressed membership blobs. No lineage, no
//! weld, no nearest-face transfer: a member either maps to one child face with the same triangle
//! row and face material, or is removed.
use super::*;
use crate::modeller::mesh::{Matrix4, Mesh};
use std::io::Write;

/// The edit's parent-to-child face correspondence (Opus1 `operations::FaceMapping`).
pub trait MembershipMap {
    fn map(&self, parent: FaceRef) -> Option<FaceRef>;
}

impl MembershipMap for crate::modeller::operations::FaceMapping {
    fn map(&self, parent: FaceRef) -> Option<FaceRef> {
        crate::modeller::operations::FaceMapping::map(self, parent)
    }
}

pub struct CarryInput<'a> {
    pub parent_binding: &'a ModelBinding,
    pub parent_features: &'a [FeatureDeclaration],
    pub parent_states: &'a [FeatureState],
    pub parent: &'a ModelAsset,
    pub child: &'a ModelAsset,
    pub mapping: &'a dyn MembershipMap,
    /// `resolve_features` on the parent record, in declaration order.
    pub resolved: &'a [ResolvedFeature],
    /// Protected feature IDs this edit explicitly released for shape-preserving reshaping:
    /// members may move but not disappear, and the declaration stays protected.
    pub shape_permitted: &'a [String],
    /// Whole-object similarity mappings the edit declared (FM14): members of these objects
    /// are exact up to the mapping instead of byte-for-byte in world coordinates.
    pub declared: &'a [crate::modeller::operations::DeclaredMapping],
    pub edit_request_id: &'a str,
    pub limits: &'a FeatureLimits,
}

#[derive(Debug, Clone)]
pub enum PlannedState {
    Carried {
        feature_id: String,
        source: CarrySource,
        parent_union_sha256: String,
        child: FaceSet,
        changed_members: u64,
        before_geometry_sha256: String,
        after_geometry_sha256: String,
        protect: bool,
        shape_permitted: bool,
        declared_mapping: Option<crate::modeller::operations::DeclaredMapping>,
    },
    Unresolved(UnresolvedFeature),
    /// A parent Unresolved state, copied byte-exact (original parent and request retained).
    Kept(FeatureState),
}

#[derive(Debug, Clone)]
pub struct CarryPlan {
    pub parent: ModelBinding,
    pub edit_request_id: String,
    pub states: Vec<PlannedState>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CarrySummary {
    pub carried: u64,
    pub unresolved: u64,
    pub kept_unresolved: u64,
    pub changed_members: u64,
    pub protected_features: u64,
    pub carried_faces: u64,
}

fn refused(feature: &str, message: impl Into<String>) -> ModelError {
    let mut e = ModelError::new(
        "feature_carry_refused",
        format!("{feature}: {}", message.into()),
        2,
    );
    e.field = Some("feature_states".into());
    e
}

fn key(p: [f64; 3]) -> [u64; 3] {
    p.map(|v| (v + 0.0).to_bits()) // -0.0 == +0.0 for exact-position identity
}

fn bits_eq<const N: usize>(a: &[f64; N], b: &[f64; N]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn transform_eq(a: &Matrix4, b: &Matrix4) -> bool {
    a.iter().zip(b).all(|(x, y)| bits_eq(x, y))
}

fn rows_eq<const N: usize>(
    a: &Option<Vec<[f64; N]>>,
    fa: usize,
    b: &Option<Vec<[f64; N]>>,
    fb: usize,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => (0..3).all(|k| bits_eq(&a[fa * 3 + k], &b[fb * 3 + k])),
        _ => false,
    }
}

/// Source-buffer exactness of one member: referenced local positions and every authored corner
/// row, byte-equal. (The triangle row and face material are checked separately for all members.)
fn corners_exact(pm: &Mesh, pf: usize, cm: &Mesh, cf: usize) -> bool {
    (0..3).all(|k| {
        bits_eq(
            &pm.positions[pm.triangles[pf][k] as usize],
            &cm.positions[cm.triangles[cf][k] as usize],
        )
    }) && rows_eq(&pm.corner_normals, pf, &cm.corner_normals, cf)
        && rows_eq(&pm.corner_uv0, pf, &cm.corner_uv0, cf)
        && rows_eq(&pm.corner_colours, pf, &cm.corner_colours, cf)
}

/// A member is exact under a declared similarity when the child transform is the recorded one,
/// every authored corner row is byte-equal, and each local position is byte-equal (instance) or
/// exactly `world(baked, parent)` (bake).
fn exact_under_mapping(
    d: &crate::modeller::operations::DeclaredMapping,
    pm: &Mesh,
    pf: usize,
    cm: &Mesh,
    cf: usize,
    child_transform: &Matrix4,
) -> bool {
    transform_eq(&d.child_transform, child_transform)
        && rows_eq(&pm.corner_normals, pf, &cm.corner_normals, cf)
        && rows_eq(&pm.corner_uv0, pf, &cm.corner_uv0, cf)
        && rows_eq(&pm.corner_colours, pf, &cm.corner_colours, cf)
        && (0..3).all(|k| {
            let a = pm.positions[pm.triangles[pf][k] as usize];
            let b = cm.positions[cm.triangles[cf][k] as usize];
            match &d.baked_matrix {
                Some(m) => bits_eq(&crate::modeller::operations::world(m, a), &b),
                None => bits_eq(&a, &b),
            }
        })
}

struct Members {
    child: Vec<FaceRef>,
    removed: u64,
    changed: u64,
}

/// Bytes admitted for a `Members::child` of `n` faces (reserved exactly).
fn members_bytes(n: usize) -> u64 {
    (n as u64).saturating_mul(FACE_REF_BYTES)
}

/// `child` is admitted to `work` (members_bytes(set.len())) before it is reserved; the caller
/// releases it or keeps it admitted as a retained output. An error abandons the whole plan and
/// its budget, so nothing is released on error.
fn map_members(
    input: &CarryInput,
    feature: &str,
    set: &FaceSet,
    protect: bool,
    work: &mut CarryBudget,
) -> ModelResult<Members> {
    let (parent, child) = (input.parent, input.child);
    let mut out = Members {
        child: budgeted_vec(work, set.len())?,
        removed: 0,
        changed: 0,
    };
    for (i, &p) in set.faces().iter().enumerate() {
        work.tick(i)?;
        let Some(c) = input.mapping.map(p) else {
            if protect {
                return Err(refused(
                    feature,
                    format!("protected member {p:?} was removed"),
                ));
            }
            out.removed += 1;
            continue;
        };
        let valid = c.object == p.object
            && c.object < child.objects.len()
            && child.objects[c.object].mesh == c.mesh
            && c.face < child.meshes[c.mesh].triangles.len();
        if !valid {
            return Err(refused(
                feature,
                format!("mapping sends {p:?} to invalid child face {c:?}"),
            ));
        }
        if out.child.last().is_some_and(|last| *last >= c) {
            return Err(refused(
                feature,
                "mapping is not strictly order-preserving on members",
            ));
        }
        let (pm, cm) = (&parent.meshes[p.mesh], &child.meshes[c.mesh]);
        if pm.triangles[p.face] != cm.triangles[c.face]
            || pm.face_materials[p.face] != cm.face_materials[c.face]
        {
            return Err(refused(
                feature,
                format!("member {p:?} -> {c:?} changed its triangle row or face material"),
            ));
        }
        let exact = match input.declared.iter().find(|d| d.object == p.object) {
            Some(d) => exact_under_mapping(d, pm, p.face, cm, c.face, &child.objects[c.object].transform),
            None => {
                transform_eq(
                    &parent.objects[p.object].transform,
                    &child.objects[c.object].transform,
                ) && corners_exact(pm, p.face, cm, c.face)
            }
        };
        if !exact {
            if protect {
                return Err(refused(
                    feature,
                    format!(
                        "protected member {p:?} changed transform, position or corner attributes"
                    ),
                ));
            }
            out.changed += 1;
        }
        out.child.push(c);
    }
    Ok(out)
}

/// Every parent corner coincident (exact position) with a protected member's corner, on the same
/// object, must keep its bytes wherever its face still exists. Removed faces have no corners.
/// Objects are walked as contiguous spans of the sorted set (no object list). Per span, the pinned
/// keys are a sorted, deduplicated `Vec<[u64; 3]>` of at most 3 × span entries, admitted to `work`
/// before reservation and released after the span; lookups are binary searches.
fn pin_coincident_corners(
    input: &CarryInput,
    feature: &str,
    set: &FaceSet,
    work: &mut CarryBudget,
) -> ModelResult<()> {
    let parent = input.parent;
    let faces = set.faces();
    let mut begin = 0;
    while begin < faces.len() {
        work.check()?;
        let object = faces[begin].object;
        let span = begin + faces[begin..].partition_point(|f| f.object == object);
        if input.declared.iter().any(|d| d.object == object) {
            // The whole object moved by one declared similarity; every member was checked
            // against the mapping and the candidate preservation scan covers every corner.
            begin = span;
            continue;
        }
        let mesh_index = parent.objects[object].mesh;
        let mesh = &parent.meshes[mesh_index];
        let keys = 3 * (span - begin);
        let pinned_bytes = (keys as u64).saturating_mul(std::mem::size_of::<[u64; 3]>() as u64);
        let mut pinned: Vec<[u64; 3]> = budgeted_vec(work, keys)?;
        for (i, f) in faces[begin..span].iter().enumerate() {
            work.tick(i)?;
            for &v in &mesh.triangles[f.face] {
                pinned.push(key(mesh.positions[v as usize]));
            }
        }
        pinned.sort_unstable();
        pinned.dedup();
        work.check()?;
        for (face, triangle) in mesh.triangles.iter().enumerate() {
            work.tick(face)?;
            for (k, &v) in triangle.iter().enumerate() {
                let position = mesh.positions[v as usize];
                if pinned.binary_search(&key(position)).is_err() {
                    continue;
                }
                let p = FaceRef {
                    object,
                    mesh: mesh_index,
                    face,
                };
                let Some(c) = input.mapping.map(p) else {
                    continue;
                };
                let child = input.child;
                if c.object != object
                    || c.object >= child.objects.len()
                    || c.mesh >= child.meshes.len()
                    || child.objects[c.object].mesh != c.mesh
                    || c.face >= child.meshes[c.mesh].triangles.len()
                {
                    return Err(refused(
                        feature,
                        format!("mapping sends {p:?} to invalid child face {c:?}"),
                    ));
                }
                let cm = &child.meshes[c.mesh];
                let moved = !bits_eq(&position, &cm.positions[cm.triangles[c.face][k] as usize])
                    || !transform_eq(
                        &parent.objects[object].transform,
                        &input.child.objects[c.object].transform,
                    );
                if moved {
                    return Err(refused(
                        feature,
                        format!("corner {k} of {p:?} coincides with a protected corner and moved"),
                    ));
                }
            }
        }
        drop(pinned);
        work.release_bytes(pinned_bytes);
        begin = span;
    }
    Ok(())
}

/// Pure: plan one state per parent feature. Refuses any protected violation; nothing is written.
///
/// One aggregate `CarryBudget` over `input.limits`:
/// - `max_working_bytes` covers the resolved input sets (retained by the caller while planning;
///   a caller that also charged them double-counts, which is conservative),
///   every retained child membership, the transient member vector of the feature being mapped and
///   the transient pinned-corner keys;
/// - `max_total_faces` covers the SUM of all carried child memberships in the plan;
/// - deadline/cancellation are checked every 4096 items in every loop, including the digests.
pub fn plan_carry(input: &CarryInput) -> ModelResult<CarryPlan> {
    if input.resolved.len() != input.parent_features.len() || input.edit_request_id.is_empty() {
        return Err(state_invalid(
            "Resolved features must match the parent declarations.",
        ));
    }
    let mut work = CarryBudget::new(input.limits);
    for resolved in input.resolved {
        if let Resolution::Resolved { set, .. } = &resolved.status {
            work.admit_bytes(set.allocated_bytes())?;
        }
    }
    let mut states: Vec<PlannedState> = budgeted_vec(&mut work, input.parent_features.len())?;
    for (declaration, resolved) in input.parent_features.iter().zip(input.resolved) {
        work.check()?;
        let id = declaration.id.as_str();
        if resolved.feature_id != id || resolved.protect != declaration.protect {
            return Err(state_invalid(format!(
                "Resolved feature {id} does not match its declaration."
            )));
        }
        let prior = input.parent_states.iter().find(|s| s.feature_id() == id);
        if let Some(FeatureState::Unresolved(_)) = prior {
            states.push(PlannedState::Kept(prior.expect("matched").clone()));
            continue;
        }
        let Resolution::Resolved { set, .. } = &resolved.status else {
            return Err(state_invalid(format!(
                "Feature {id} is unresolved without a stored state."
            )));
        };
        if set.is_empty() {
            return Err(state_invalid(format!("Feature {id} membership is empty.")));
        }
        let parent_union_sha256 = domain_sha256(set.faces(), &work)?;
        let source = match prior {
            Some(FeatureState::Carried(c)) => {
                if c.membership_sha256 != parent_union_sha256 {
                    return Err(changed(format!(
                        "Resolved {id} differs from its carried membership."
                    )));
                }
                CarrySource::PriorCarry {
                    revision: input.parent_binding.clone(),
                    membership_sha256: c.membership_sha256.clone(),
                }
            }
            _ => CarrySource::DeclaredSelections {
                selections: declaration.selections.clone(),
            },
        };
        let reserved = members_bytes(set.len());
        let permitted = declaration.protect && input.shape_permitted.iter().any(|p| p == id);
        let exact = declaration.protect && !permitted;
        let members = map_members(input, id, set, exact, &mut work)?;
        if permitted && members.removed > 0 {
            return Err(refused(
                id,
                "a shape-permitted protected feature lost members; only motion is permitted",
            ));
        }
        if members.removed > 0 {
            // map_members already refused a protected removal. Nothing is retained.
            drop(members.child);
            work.release_bytes(reserved);
            states.push(PlannedState::Unresolved(UnresolvedFeature {
                feature_id: id.into(),
                parent: input.parent_binding.clone(),
                edit_request_id: input.edit_request_id.into(),
                source,
                parent_union_sha256,
                parent_faces: set.len() as u64,
                removed_members: members.removed,
                reason: format!(
                    "{} of {} members removed by the edit",
                    members.removed,
                    set.len()
                ),
            }));
            continue;
        }
        // A retained output: its faces count toward the plan's aggregate; its bytes stay admitted.
        work.admit_faces(members.child.len() as u64)?;
        if exact {
            pin_coincident_corners(input, id, set, &mut work)?;
        }
        let child = FaceSet::from_sorted_unique(input.child, members.child)?;
        if child.len() != set.len() {
            return Err(refused(id, "mapping is not injective on members"));
        }
        if child.allocated_bytes() > reserved {
            work.admit_bytes(child.allocated_bytes() - reserved)?;
        }
        let before = member_geometry_sha256(input.parent, set.faces(), &work)?;
        let after = member_geometry_sha256(input.child, child.faces(), &work)?;
        // Members on objects moved by a declared similarity: record that mapping. A feature
        // spanning objects with different mappings records none and must then be byte-exact.
        let mut objects: Vec<usize> = set.faces().iter().map(|f| f.object).collect();
        objects.dedup();
        let mappings: Vec<_> = objects
            .iter()
            .filter_map(|o| input.declared.iter().find(|d| d.object == *o))
            .collect();
        let declared_mapping = (mappings.len() == objects.len() && mappings.len() == 1)
            .then(|| mappings[0].clone());
        if exact && (members.changed != 0 || (before != after && declared_mapping.is_none())) {
            return Err(refused(id, "protected geometry digest changed"));
        }
        let declared_mapping = declared_mapping.filter(|_| before != after);
        let reshaped = permitted && (members.changed != 0 || before != after);
        states.push(PlannedState::Carried {
            feature_id: id.into(),
            source,
            parent_union_sha256,
            child,
            changed_members: members.changed,
            before_geometry_sha256: before,
            after_geometry_sha256: after,
            protect: declaration.protect,
            shape_permitted: reshaped,
            declared_mapping,
        });
    }
    Ok(CarryPlan {
        parent: input.parent_binding.clone(),
        edit_request_id: input.edit_request_id.into(),
        states,
    })
}

/// Encode a child membership exactly as the resolver reads it: u64le (object, mesh, face).
/// Test oracle only: unbounded, so it is not part of the production API.
#[cfg(test)]
fn membership_bytes(set: &FaceSet) -> Vec<u8> {
    set.faces()
        .iter()
        .flat_map(|f| [f.object as u64, f.mesh as u64, f.face as u64])
        .flat_map(u64::to_le_bytes)
        .collect()
}

/// Write child membership blobs (content-addressed; safe before the revision is registered)
/// and return the states for `RevisionRecord.feature_states`, in declaration order.
///
/// `limits` are the same limits the plan was made under (explicit; the plan does not carry
/// them). Deadline/cancellation are checked on entry (even for an empty plan), per state, and
/// every 4096 faces inside each blob write; a stop inside a write surfaces as that budget/cancel
/// error, never as store IO. The aggregate blob bytes (24 per carried face) must fit
/// `limits.selection.max_publication_bytes`, refused before anything is written. Blobs already
/// finished stay as unreferenced content-addressed files (as for any abandoned edit); the
/// interrupted one leaves `store::put_blob`'s `blobs/.<uuid>.pending` temporary, which put_blob
/// does not remove on an encode error (store.rs, not this file).
pub fn persist_carry(
    document: &Path,
    plan: CarryPlan,
    limits: &FeatureLimits,
) -> ModelResult<(Vec<FeatureState>, CarrySummary)> {
    let mut work = CarryBudget::new(limits);
    // Checked even for an empty or all-Unresolved plan.
    work.check()?;
    // Aggregate publication bytes of every membership blob, refused before any blob is written.
    let mut published: u64 = 0;
    for state in &plan.states {
        if let PlannedState::Carried { child, .. } = state {
            published = (child.len() as u64)
                .checked_mul(24)
                .and_then(|b| published.checked_add(b))
                .filter(|&t| t <= limits.selection.max_publication_bytes)
                .ok_or_else(|| {
                    budget(
                        "max_publication_bytes",
                        format!(
                            "Carried membership blobs exceed {} bytes in aggregate.",
                            limits.selection.max_publication_bytes
                        ),
                    )
                })?;
        }
    }
    let mut summary = CarrySummary::default();
    let mut out: Vec<FeatureState> = budgeted_vec(&mut work, plan.states.len())?;
    for state in plan.states {
        // Per state; carried states also tick every 4096 faces inside the blob write.
        work.check()?;
        match state {
            PlannedState::Kept(kept) => {
                summary.kept_unresolved += 1;
                out.push(kept);
            }
            PlannedState::Unresolved(u) => {
                summary.unresolved += 1;
                out.push(FeatureState::Unresolved(u));
            }
            PlannedState::Carried {
                feature_id,
                source,
                parent_union_sha256,
                child,
                changed_members,
                before_geometry_sha256,
                after_geometry_sha256,
                protect,
                shape_permitted,
                declared_mapping,
            } => {
                let faces = child.len() as u64;
                // Streams the blob and the FaceSet domain digest in one pass.
                let mut domain = Sha256::new();
                domain.update(FACE_SET_DOMAIN);
                domain.update(faces.to_le_bytes());
                let mut stopped: Option<ModelError> = None;
                let written = store::put_blob(
                    document,
                    BufferKind::SelectionFaces,
                    ComponentType::U64,
                    3,
                    faces,
                    |w: &mut dyn Write| {
                        for (i, f) in child.faces().iter().enumerate() {
                            if let Err(e) = work.tick(i) {
                                stopped = Some(e);
                                return Err(std::io::Error::other("feature carry stopped"));
                            }
                            for v in [f.object as u64, f.mesh as u64, f.face as u64] {
                                let bytes = v.to_le_bytes();
                                domain.update(bytes);
                                w.write_all(&bytes)?;
                            }
                        }
                        Ok(())
                    },
                );
                if let Some(e) = stopped {
                    return Err(e);
                }
                let membership = written?;
                let membership_sha256 = crate::evidence::hex_lower(&domain.finalize());
                summary.carried += 1;
                summary.changed_members += changed_members;
                summary.protected_features += u64::from(protect);
                summary.carried_faces += faces;
                out.push(FeatureState::Carried(CarriedFeature {
                    feature_id,
                    parent: plan.parent.clone(),
                    edit_request_id: plan.edit_request_id.clone(),
                    source,
                    parent_union_sha256,
                    membership,
                    membership_sha256,
                    faces,
                    changed_members,
                    before_geometry_sha256,
                    after_geometry_sha256,
                    protect,
                    shape_permitted,
                    declared_mapping,
                }));
            }
        }
    }
    Ok((out, summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::mesh::{IDENTITY, ModelObject};

    // Mesh "pair": quad A = faces 0,1 (x in [0,1]); quad B = faces 2,3 (x in [1,2]); A and B share
    // vertices 1 and 4 by INDEX. Mesh "soup" (index 1) is the same four faces with independent
    // corners (12 positions), so A and B share positions but no indices.
    const P: [[f64; 3]; 6] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [1.0, 1.0, 0.0],
        [2.0, 1.0, 0.0],
    ];
    const T: [[u32; 3]; 4] = [[0, 1, 4], [0, 4, 3], [1, 2, 5], [1, 5, 4]];

    fn mesh(id: &str, positions: Vec<[f64; 3]>, triangles: Vec<[u32; 3]>) -> Mesh {
        let n = triangles.len();
        Mesh {
            id: id.into(),
            positions,
            triangles,
            corner_normals: Some(vec![[0.0, 0.0, 1.0]; n * 3]),
            corner_uv0: None,
            corner_colours: None,
            face_materials: vec![None; n],
        }
    }
    fn soup() -> Mesh {
        let positions = T.iter().flatten().map(|&v| P[v as usize]).collect();
        let triangles = (0..4u32).map(|f| [3 * f, 3 * f + 1, 3 * f + 2]).collect();
        mesh("soup", positions, triangles)
    }
    fn translate(x: f64) -> Matrix4 {
        let mut m = IDENTITY;
        m[0][3] = x;
        m
    }
    /// Object 0 and object 1 place "pair" (object 1 at x+10); object 2 places "soup" at x+20.
    fn parent() -> ModelAsset {
        let object = |id: &str, mesh, transform| ModelObject {
            id: id.into(),
            name: id.into(),
            mesh,
            transform,
        };
        ModelAsset {
            meshes: vec![mesh("pair", P.to_vec(), T.to_vec()), soup()],
            objects: vec![
                object("a", 0, IDENTITY),
                object("b", 0, translate(10.0)),
                object("s", 1, translate(20.0)),
            ],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    /// Contract semantics of FaceMapping: stable objects, per-object current mesh, sorted removed
    /// PARENT faces, no compaction beyond removed faces. Literal test input, not Opus1's code.
    struct Map {
        mesh: Vec<usize>,
        removed: Vec<(usize, usize)>,
    }
    impl MembershipMap for Map {
        fn map(&self, p: FaceRef) -> Option<FaceRef> {
            if self.removed.contains(&(p.object, p.face)) {
                return None;
            }
            let shift = self
                .removed
                .iter()
                .filter(|&&(o, f)| o == p.object && f < p.face)
                .count();
            Some(FaceRef {
                object: p.object,
                mesh: self.mesh[p.object],
                face: p.face - shift,
            })
        }
    }
    fn identity() -> Map {
        Map {
            mesh: vec![0, 0, 1],
            removed: vec![],
        }
    }

    fn binding() -> ModelBinding {
        ModelBinding {
            document_id: "doc".into(),
            revision: "r0002".into(),
            revision_sha256: "a".repeat(64),
        }
    }
    fn declaration(id: &str, protect: bool) -> FeatureDeclaration {
        let model = ModelBinding {
            revision: "r0001".into(),
            ..binding()
        };
        FeatureDeclaration {
            revisions: Vec::new(),
            constraints: Vec::new(),
            source_bindings: Vec::new(),
            id: id.into(),
            name: id.into(),
            selections: vec![SelectionRef {
                id: "s0001".into(),
                record_sha256: "b".repeat(64),
                membership_sha256: "c".repeat(64),
                model: model.clone(),
            }],
            carry: vec![CarryProof {
                source: model.clone(),
                parent: model,
                inventory_sha256: "d".repeat(64),
                mesh_count: 2,
                object_count: 3,
                material_count: 0,
                texture_count: 0,
            }],
            protect,
            description: None,
            kind: None,
        }
    }
    fn resolved(
        asset: &ModelAsset,
        d: &FeatureDeclaration,
        faces: &[(usize, usize, usize)],
    ) -> ResolvedFeature {
        let set = FaceSet::from_faces(
            asset,
            faces
                .iter()
                .map(|&(object, mesh, face)| FaceRef { object, mesh, face }),
        )
        .unwrap();
        ResolvedFeature {
            feature_id: d.id.clone(),
            name: d.name.clone(),
            protect: d.protect,
            status: Resolution::Resolved {
                set,
                source: CarrySource::DeclaredSelections {
                    selections: d.selections.clone(),
                },
            },
        }
    }
    fn plan(
        parent: &ModelAsset,
        child: &ModelAsset,
        map: &Map,
        decls: &[FeatureDeclaration],
        states: &[FeatureState],
        res: &[ResolvedFeature],
    ) -> ModelResult<CarryPlan> {
        plan_with(
            &FeatureLimits::default(),
            parent,
            child,
            map,
            decls,
            states,
            res,
        )
    }
    fn plan_with(
        limits: &FeatureLimits,
        parent: &ModelAsset,
        child: &ModelAsset,
        map: &Map,
        decls: &[FeatureDeclaration],
        states: &[FeatureState],
        res: &[ResolvedFeature],
    ) -> ModelResult<CarryPlan> {
        plan_carry(&CarryInput {
            parent_binding: &binding(),
            parent_features: decls,
            parent_states: states,
            parent,
            child,
            mapping: map,
            resolved: res,
            shape_permitted: &[],
            declared: &[],
            edit_request_id: "req-1",
            limits,
        })
    }
    fn carried(p: &PlannedState) -> (&FaceSet, u64, &str, &str) {
        match p {
            PlannedState::Carried {
                child,
                changed_members,
                before_geometry_sha256,
                after_geometry_sha256,
                ..
            } => (
                child,
                *changed_members,
                before_geometry_sha256.as_str(),
                after_geometry_sha256.as_str(),
            ),
            other => panic!("expected Carried, got {other:?}"),
        }
    }
    fn refusal(r: ModelResult<CarryPlan>) -> String {
        let e = r.expect_err("expected a refusal");
        assert_eq!(e.exit_code, 2, "{}", e.message);
        e.code
    }
    fn faces(set: &FaceSet) -> Vec<(usize, usize, usize)> {
        set.faces()
            .iter()
            .map(|f| (f.object, f.mesh, f.face))
            .collect()
    }

    #[test]
    fn unchanged_edit_carries_protected_and_unprotected_features_exactly() {
        let p = parent();
        let decls = [declaration("f0001", true), declaration("f0002", false)];
        let res = [
            resolved(&p, &decls[0], &[(0, 0, 0), (0, 0, 1)]),
            resolved(&p, &decls[1], &[(1, 0, 2), (1, 0, 3)]),
        ];
        let out = plan(&p, &p.clone(), &identity(), &decls, &[], &res).unwrap();
        for (state, want) in out
            .states
            .iter()
            .zip([vec![(0, 0, 0), (0, 0, 1)], vec![(1, 0, 2), (1, 0, 3)]])
        {
            let (set, changed, before, after) = carried(state);
            assert_eq!((faces(set), changed), (want, 0));
            assert_eq!(before, after);
        }
    }

    #[test]
    fn unprotected_topology_preserving_motion_is_carried_with_changed_count() {
        let p = parent();
        let mut c = p.clone();
        c.meshes[0].positions[5][2] = 0.25; // vertex 5 is used only by faces 2 and 3 (quad B)
        let decls = [declaration("f0001", false)];
        let res = [resolved(&p, &decls[0], &[(0, 0, 2), (0, 0, 3), (0, 0, 0)])];
        let out = plan(&p, &c, &identity(), &decls, &[], &res).unwrap();
        let (set, changed, before, after) = carried(&out.states[0]);
        assert_eq!(faces(set), vec![(0, 0, 0), (0, 0, 2), (0, 0, 3)]);
        assert_eq!(changed, 2);
        assert_ne!(before, after);
    }

    #[test]
    fn protected_motion_transform_or_normal_change_refuses() {
        let p = parent();
        let decls = [declaration("f0001", true)];
        let res = [resolved(&p, &decls[0], &[(0, 0, 0), (0, 0, 1)])];
        let mut moved = p.clone();
        moved.meshes[0].positions[4][2] = 0.1; // shared by A and B: protected A moves
        assert_eq!(
            refusal(plan(&p, &moved, &identity(), &decls, &[], &res)),
            "feature_carry_refused"
        );
        let mut transformed = p.clone();
        transformed.objects[0].transform = translate(0.5);
        assert_eq!(
            refusal(plan(&p, &transformed, &identity(), &decls, &[], &res)),
            "feature_carry_refused"
        );
        let mut normals = p.clone();
        normals.meshes[0].corner_normals.as_mut().unwrap()[0] = [0.0, 1.0, 0.0]; // authored normal of face 0
        assert_eq!(
            refusal(plan(&p, &normals, &identity(), &decls, &[], &res)),
            "feature_carry_refused"
        );
        // A signed-zero rewrite of the transform is still a changed source buffer.
        let mut zero = p.clone();
        zero.objects[0].transform[0][3] = -0.0;
        assert_eq!(
            refusal(plan(&p, &zero, &identity(), &decls, &[], &res)),
            "feature_carry_refused"
        );
    }

    #[test]
    fn soup_corner_coincident_with_a_protected_corner_is_pinned() {
        // In the soup, A's faces (0,1) and B's faces (2,3) share positions (1,0,0) and (1,1,0) by
        // value only. Moving B's copy of (1,0,0) leaves A's own rows untouched but would crack.
        let p = parent();
        let decls = [declaration("f0001", true)];
        let res = [resolved(&p, &decls[0], &[(2, 1, 0), (2, 1, 1)])];
        let mut crack = p.clone();
        crack.meshes[1].positions[6][2] = 0.1; // face 2 corner 0 = old vertex 1 = (1,0,0)
        assert_eq!(
            refusal(plan(&p, &crack, &identity(), &decls, &[], &res)),
            "feature_carry_refused"
        );
        // Moving a B-only corner, (2,0,0) = face 2 corner 1, is allowed.
        let mut free = p.clone();
        free.meshes[1].positions[7][2] = 0.1;
        let out = plan(&p, &free, &identity(), &decls, &[], &res).unwrap();
        let (set, changed, before, after) = carried(&out.states[0]);
        assert_eq!(
            (faces(set), changed, before == after),
            (vec![(2, 1, 0), (2, 1, 1)], 0, true)
        );
    }

    #[test]
    fn copy_on_write_keeps_the_protected_instance_and_remaps_the_edited_one() {
        let p = parent();
        let decls = [declaration("f0001", true), declaration("f0002", false)];
        let res = [
            resolved(&p, &decls[0], &[(1, 0, 0), (1, 0, 1)]),
            resolved(&p, &decls[1], &[(0, 0, 2), (0, 0, 3)]),
        ];
        // COW: object 0 gets a new mesh 2 (copy of "pair" with vertex 5 moved); object 1 keeps mesh 0.
        let mut cow = p.clone();
        let mut edited = p.meshes[0].clone();
        edited.positions[5][2] = 0.3;
        cow.meshes.push(edited);
        cow.objects[0].mesh = 2;
        let map = Map {
            mesh: vec![2, 0, 1],
            removed: vec![],
        };
        let out = plan(&p, &cow, &map, &decls, &[], &res).unwrap();
        assert_eq!(faces(carried(&out.states[0]).0), vec![(1, 0, 0), (1, 0, 1)]);
        let (set, changed, _, _) = carried(&out.states[1]);
        assert_eq!((faces(set), changed), (vec![(0, 2, 2), (0, 2, 3)], 2));
        // Without COW the shared mesh changes under the protected instance: refused.
        let mut in_place = p.clone();
        in_place.meshes[0].positions[4][2] = 0.3; // vertex 4 is in the protected faces 0 and 1
        assert_eq!(
            refusal(plan(&p, &in_place, &identity(), &decls, &[], &res)),
            "feature_carry_refused"
        );
    }

    #[test]
    fn component_removal_remaps_survivors_and_unresolves_or_refuses_removed_members() {
        let p = parent();
        // Remove quad A (object 0 faces 0,1) without vertex compaction.
        let mut c = p.clone();
        c.meshes.push(Mesh {
            triangles: vec![T[2], T[3]],
            corner_normals: Some(vec![[0.0, 0.0, 1.0]; 6]),
            face_materials: vec![None; 2],
            ..p.meshes[0].clone()
        });
        c.objects[0].mesh = 2;
        let map = Map {
            mesh: vec![2, 0, 1],
            removed: vec![(0, 0), (0, 1)],
        };
        let decls = [declaration("f0001", false), declaration("f0002", false)];
        let res = [
            resolved(&p, &decls[0], &[(0, 0, 2), (0, 0, 3)]),
            resolved(&p, &decls[1], &[(0, 0, 1), (0, 0, 2)]),
        ];
        let out = plan(&p, &c, &map, &decls, &[], &res).unwrap();
        let (set, changed, before, after) = carried(&out.states[0]);
        assert_eq!(
            (faces(set), changed, before == after),
            (vec![(0, 2, 0), (0, 2, 1)], 0, true)
        );
        match &out.states[1] {
            PlannedState::Unresolved(u) => assert_eq!((u.removed_members, u.parent_faces), (1, 2)),
            other => panic!("expected Unresolved, got {other:?}"),
        }
        let protected = [declaration("f0001", true)];
        let res = [resolved(&p, &protected[0], &[(0, 0, 1), (0, 0, 2)])];
        assert_eq!(
            refusal(plan(&p, &c, &map, &protected, &[], &res)),
            "feature_carry_refused"
        );
        // A mapping that is off by one after removal changes the triangle row: refused.
        let off = Map {
            mesh: vec![2, 0, 1],
            removed: vec![(0, 0)],
        };
        let res = [resolved(&p, &decls[0], &[(0, 0, 2), (0, 0, 3)])];
        assert_eq!(
            refusal(plan(&p, &c, &off, &decls[..1], &[], &res)),
            "feature_carry_refused"
        );
    }

    #[test]
    fn prior_states_bind_sources_and_unresolved_is_kept_byte_exact() {
        let p = parent();
        let decls = [declaration("f0001", false), declaration("f0002", false)];
        let res = [
            resolved(&p, &decls[0], &[(0, 0, 0)]),
            resolved(&p, &decls[1], &[(1, 0, 0)]),
        ];
        let old = ModelBinding {
            revision: "r0001".into(),
            ..binding()
        };
        let unresolved = FeatureState::Unresolved(UnresolvedFeature {
            feature_id: "f0002".into(),
            parent: old.clone(),
            edit_request_id: "earlier".into(),
            source: CarrySource::DeclaredSelections {
                selections: decls[1].selections.clone(),
            },
            parent_union_sha256: "e".repeat(64),
            parent_faces: 3,
            removed_members: 1,
            reason: "1 of 3 members removed by the edit".into(),
        });
        let prior_carried = |sha: String| {
            FeatureState::Carried(CarriedFeature {
                declared_mapping: None,
                feature_id: "f0001".into(),
                parent: old.clone(),
                edit_request_id: "earlier".into(),
                source: CarrySource::DeclaredSelections {
                    selections: decls[0].selections.clone(),
                },
                parent_union_sha256: "f".repeat(64),
                membership: BufferRef {
                    path: format!("blobs/{}", "1".repeat(64)),
                    sha256: "1".repeat(64),
                    byte_length: 24,
                    count: 1,
                    component_type: ComponentType::U64,
                    arity: 3,
                    kind: BufferKind::SelectionFaces,
                },
                membership_sha256: sha,
                faces: 1,
                changed_members: 0,
                before_geometry_sha256: "2".repeat(64),
                after_geometry_sha256: "2".repeat(64),
                protect: false,
                shape_permitted: false,
            })
        };
        let digest = match &res[0].status {
            Resolution::Resolved { set, .. } => set.membership_sha256(),
            _ => unreachable!(),
        };
        let states = [prior_carried(digest.clone()), unresolved.clone()];
        let out = plan(&p, &p.clone(), &identity(), &decls, &states, &res).unwrap();
        match &out.states[0] {
            PlannedState::Carried {
                source,
                parent_union_sha256,
                ..
            } => {
                assert_eq!(
                    source,
                    &CarrySource::PriorCarry {
                        revision: binding(),
                        membership_sha256: digest.clone()
                    }
                );
                assert_eq!(parent_union_sha256, &digest);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&out.states[1], PlannedState::Kept(k) if *k == unresolved));
        // A resolved set that differs from the prior carried membership is a changed artifact.
        let stale = [prior_carried("9".repeat(64)), unresolved];
        let e = plan(&p, &p.clone(), &identity(), &decls, &stale, &res).unwrap_err();
        assert_eq!(e.code, "model_artifact_changed");
    }

    #[test]
    fn invalid_or_non_injective_mappings_refuse() {
        let p = parent();
        let decls = [declaration("f0001", false)];
        let res = [resolved(&p, &decls[0], &[(0, 0, 0), (0, 0, 1)])];
        struct Bad(Box<dyn Fn(FaceRef) -> Option<FaceRef>>);
        impl MembershipMap for Bad {
            fn map(&self, p: FaceRef) -> Option<FaceRef> {
                (self.0)(p)
            }
        }
        for bad in [
            Bad(Box::new(|p: FaceRef| Some(FaceRef { face: 99, ..p }))), // out of range
            Bad(Box::new(|p: FaceRef| Some(FaceRef { object: 1, ..p }))), // object changed
            Bad(Box::new(|p: FaceRef| Some(FaceRef { mesh: 1, ..p }))),  // not the object's mesh
            Bad(Box::new(|p: FaceRef| Some(FaceRef { face: 0, ..p }))),  // two members -> one face
            Bad(Box::new(|p: FaceRef| {
                Some(FaceRef {
                    face: 1 - p.face,
                    ..p
                })
            })), // order reversed
        ] {
            let limits = FeatureLimits::default();
            let r = plan_carry(&CarryInput {
                parent_binding: &binding(),
                parent_features: &decls,
                parent_states: &[],
                parent: &p,
                child: &p,
                mapping: &bad,
                resolved: &res,
                shape_permitted: &[],
                declared: &[],
                edit_request_id: "req-1",
                limits: &limits,
            });
            assert_eq!(refusal(r), "feature_carry_refused");
        }
    }

    /// The pinned-corner keys are admitted before they are reserved. The exact peak for one
    /// protected two-face soup feature is: the resolved input set + one planned state + the two
    /// mapped members + 3 × 2 pinned keys. One byte less refuses on `max_working_bytes`; the SAME
    /// feature unprotected (no pin buffer) plans within that byte less, so the pin admission is
    /// what refused.
    #[test]
    fn pinned_corner_keys_are_admitted_against_a_low_byte_cap() {
        let p = parent();
        let decls = [declaration("f0001", true)];
        let res = [resolved(&p, &decls[0], &[(2, 1, 0), (2, 1, 1)])];
        let Resolution::Resolved { set, .. } = &res[0].status else {
            unreachable!()
        };
        let peak = set.allocated_bytes()
            + std::mem::size_of::<PlannedState>() as u64
            + 2 * FACE_REF_BYTES
            + 6 * std::mem::size_of::<[u64; 3]>() as u64;
        let cap = |bytes| FeatureLimits {
            max_working_bytes: bytes,
            ..FeatureLimits::default()
        };
        plan_with(&cap(peak), &p, &p, &identity(), &decls, &[], &res).unwrap();
        let e = plan_with(&cap(peak - 1), &p, &p, &identity(), &decls, &[], &res).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref()),
            ("feature_budget_exceeded", Some("max_working_bytes"))
        );
        let unprotected = [declaration("f0001", false)];
        let res = [resolved(&p, &unprotected[0], &[(2, 1, 0), (2, 1, 1)])];
        plan_with(&cap(peak - 1), &p, &p, &identity(), &unprotected, &[], &res).unwrap();
    }

    /// Many features, each within `max_total_faces` alone, refuse together in the planner.
    #[test]
    fn many_features_refuse_on_the_aggregate_face_count() {
        let p = parent();
        let decls: Vec<_> = (1..=4)
            .map(|i| declaration(&format!("f000{i}"), false))
            .collect();
        let res: Vec<_> = decls
            .iter()
            .map(|d| resolved(&p, d, &[(0, 0, 0), (0, 0, 1)]))
            .collect();
        let faces = |n| FeatureLimits {
            max_total_faces: n,
            ..FeatureLimits::default()
        };
        let out = plan_with(&faces(8), &p, &p, &identity(), &decls, &[], &res).unwrap();
        assert_eq!(out.states.len(), 4);
        let e = plan_with(&faces(7), &p, &p, &identity(), &decls, &[], &res).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.field.as_deref()),
            ("feature_budget_exceeded", Some("max_total_faces"))
        );
    }

    /// Hashing loops observe cancellation: the planner, both digests and the FaceSet domain hash.
    #[test]
    fn cancellation_stops_planning_and_hashing() {
        let p = parent();
        let decls = [declaration("f0001", false)];
        let res = [resolved(&p, &decls[0], &[(0, 0, 0), (0, 0, 1)])];
        let limits = FeatureLimits {
            selection: SelectionStoreLimits {
                cancellation: Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                    true,
                ))),
                ..SelectionStoreLimits::default()
            },
            ..FeatureLimits::default()
        };
        let cancelled = |r: ModelResult<String>| {
            let e = r.unwrap_err();
            (e.code, e.exit_code)
        };
        let want = ("selection_cancelled".to_string(), 130);
        let e = plan_with(&limits, &p, &p, &identity(), &decls, &[], &res).unwrap_err();
        assert_eq!((e.code, e.exit_code), want);
        let Resolution::Resolved { set, .. } = &res[0].status else {
            unreachable!()
        };
        let work = CarryBudget::new(&limits);
        assert_eq!(cancelled(domain_sha256(set.faces(), &work)), want);
        assert_eq!(
            cancelled(member_geometry_sha256(&p, set.faces(), &work)),
            want
        );
        // Uncancelled, the streamed domain hash equals FaceSet's own digest.
        let free = FeatureLimits::default();
        assert_eq!(
            domain_sha256(set.faces(), &CarryBudget::new(&free)).unwrap(),
            set.membership_sha256()
        );
    }

    #[test]
    fn membership_bytes_round_trip_the_resolver_layout_and_digest() {
        let p = parent();
        let set = FaceSet::from_faces(
            &p,
            [
                FaceRef {
                    object: 2,
                    mesh: 1,
                    face: 3,
                },
                FaceRef {
                    object: 0,
                    mesh: 0,
                    face: 1,
                },
            ],
        )
        .unwrap();
        let bytes = membership_bytes(&set);
        assert_eq!(bytes.len(), 48);
        let mut h = Sha256::new();
        h.update(FACE_SET_DOMAIN);
        h.update(2u64.to_le_bytes());
        h.update(&bytes);
        assert_eq!(
            crate::evidence::hex_lower(&h.finalize()),
            set.membership_sha256()
        );
        assert_eq!(
            &bytes[..24],
            [0u64, 0, 1]
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>()
                .as_slice()
        );
    }
}
