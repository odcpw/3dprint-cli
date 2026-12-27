use super::{AccuracyPolicy, Point, Quantizer, Result, WorkBudget, error};
use serde::{Deserialize, Serialize};

#[cfg(test)]
#[path = "allocation_evidence.rs"]
mod allocation_evidence;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ring {
    pub points: Vec<Point>,
}
/// Exact closed bounds used only to exclude impossible contour relationships.
/// Input coordinates, winding predicates and diagnostic pair order are unchanged.
#[derive(Clone, Copy)]
struct RingBounds {
    min: Point,
    max: Point,
}

fn validation_edge_bounds(ring: &Ring, edge: usize) -> RingBounds {
    let a = ring.points[edge];
    let b = ring.points[(edge + 1) % ring.points.len()];
    RingBounds {
        min: Point {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
        },
        max: Point {
            x: a.x.max(b.x),
            y: a.y.max(b.y),
        },
    }
}

struct ValidationEdgeNode {
    bounds: RingBounds,
    first: usize,
    end: usize,
    children: Option<[usize; 2]>,
}

/// Only candidate enumeration changes. Closed integer bounds exclude no
/// touching segment; sorted original edge IDs preserve the exhaustive loop's
/// lexicographic first error. Storage is O(n); a median tree has logarithmic
/// depth even for coincident boxes. Dense overlap can still require O(n^2)
/// exact tests, each charged to the caller's unchanged work allowance.
struct ValidationEdgeIndex {
    boxes: Vec<RingBounds>,
    order: Vec<usize>,
    nodes: Vec<ValidationEdgeNode>,
}
impl ValidationEdgeIndex {
    fn new(ring: &Ring, budget: &mut WorkBudget) -> Result<Self> {
        use std::mem::size_of;
        let n = ring.points.len();
        let node_limit = n.checked_mul(2).ok_or_else(allocation_overflow)?;
        let bytes = n
            .checked_mul(size_of::<RingBounds>() + size_of::<usize>())
            .and_then(|b| {
                node_limit
                    .checked_mul(size_of::<ValidationEdgeNode>())
                    .and_then(|nodes| b.checked_add(nodes))
            })
            .ok_or_else(allocation_overflow)?;
        budget.charge(bytes as u64, 0)?;
        let mut index = Self {
            boxes: Vec::new(),
            order: Vec::new(),
            nodes: Vec::new(),
        };
        index
            .boxes
            .try_reserve_exact(n)
            .map_err(|_| allocation_overflow())?;
        index
            .order
            .try_reserve_exact(n)
            .map_err(|_| allocation_overflow())?;
        index
            .nodes
            .try_reserve_exact(node_limit)
            .map_err(|_| allocation_overflow())?;
        // One work unit per edge, charged once (no per-edge clock read).
        budget.charge(0, n as u64)?;
        for i in 0..n {
            index.boxes.push(validation_edge_bounds(ring, i));
            index.order.push(i);
        }
        if n > 0 {
            index.build(0, n, budget)?;
        }
        Ok(index)
    }

    fn build(&mut self, first: usize, end: usize, budget: &mut WorkBudget) -> Result<usize> {
        let mut bounds = self.boxes[self.order[first]];
        budget.charge(0, (end - first) as u64)?;
        for &i in &self.order[first..end] {
            let b = self.boxes[i];
            bounds.min.x = bounds.min.x.min(b.min.x);
            bounds.min.y = bounds.min.y.min(b.min.y);
            bounds.max.x = bounds.max.x.max(b.max.x);
            bounds.max.y = bounds.max.y.max(b.max.y);
        }
        let id = self.nodes.len();
        self.nodes.push(ValidationEdgeNode {
            bounds,
            first,
            end,
            children: None,
        });
        if end - first > 8 {
            let x_axis = i128::from(bounds.max.x) - i128::from(bounds.min.x)
                >= i128::from(bounds.max.y) - i128::from(bounds.min.y);
            let boxes = &self.boxes;
            // Charge and checkpoint the same bounded median-partition step
            // used by the mesh face index. No geometry or source order moves.
            budget.charge(
                0,
                ((end - first) as u64)
                    .checked_mul(4)
                    .ok_or_else(allocation_overflow)?,
            )?;
            let mid = first + (end - first) / 2;
            self.order[first..end].select_nth_unstable_by_key(mid - first, |&i| {
                let b = boxes[i];
                let center = if x_axis {
                    i128::from(b.min.x) + i128::from(b.max.x)
                } else {
                    i128::from(b.min.y) + i128::from(b.max.y)
                };
                (center, i)
            });
            budget.checkpoint()?;
            let left = self.build(first, mid, budget)?;
            let right = self.build(mid, end, budget)?;
            self.nodes[id].children = Some([left, right]);
        }
        Ok(id)
    }

    fn query(
        &self,
        bounds: RingBounds,
        candidates: &mut Vec<usize>,
        budget: &mut WorkBudget,
    ) -> Result<()> {
        budget.checkpoint()?;
        if candidates.capacity() < self.boxes.len() {
            return Err(error(
                "resource_budget",
                "Validation query scratch was not reserved.",
            ));
        }
        candidates.clear();
        // Visited nodes and leaf entries are counted locally and charged once
        // per query with the sort: the same work units, one clock read.
        let mut visited = 0u64;
        if !self.nodes.is_empty() {
            self.visit(0, &bounds, candidates, &mut visited);
        }
        // The caller reserves n slots once; each indexed edge occurs in one
        // leaf, so no query reallocates. Sort only matching IDs, never points.
        budget.charge(
            0,
            (candidates.len() as u64)
                .checked_mul(u64::from(candidates.len().max(1).ilog2()) + 1)
                .and_then(|n| n.checked_add(visited))
                .ok_or_else(allocation_overflow)?,
        )?;
        candidates.sort_unstable();
        Ok(())
    }

    fn visit(&self, id: usize, bounds: &RingBounds, candidates: &mut Vec<usize>, work: &mut u64) {
        *work += 1;
        let node = &self.nodes[id];
        if node.bounds.disjoint(bounds) {
            return;
        }
        if let Some([left, right]) = node.children {
            self.visit(left, bounds, candidates, work);
            self.visit(right, bounds, candidates, work);
        } else {
            let leaf = &self.order[node.first..node.end];
            *work += leaf.len() as u64;
            for &i in leaf {
                if !self.boxes[i].disjoint(bounds) {
                    candidates.push(i);
                }
            }
        }
    }
}

impl RingBounds {
    fn new(ring: &Ring) -> Self {
        let mut result = Self {
            min: ring.points[0],
            max: ring.points[0],
        };
        for point in &ring.points[1..] {
            result.min.x = result.min.x.min(point.x);
            result.min.y = result.min.y.min(point.y);
            result.max.x = result.max.x.max(point.x);
            result.max.y = result.max.y.max(point.y);
        }
        result
    }
    fn disjoint(&self, other: &Self) -> bool {
        self.max.x < other.min.x
            || other.max.x < self.min.x
            || self.max.y < other.min.y
            || other.max.y < self.min.y
    }
    fn encloses(&self, other: &Self) -> bool {
        self.min.x <= other.min.x
            && self.min.y <= other.min.y
            && self.max.x >= other.max.x
            && self.max.y >= other.max.y
    }
}

/// Closed-box broadphase for complete rings. Reuses the already metered median
/// index; every query returns ascending original IDs. Shared vertices, touching
/// bounds and containment candidates remain included. No polygon point moves.
pub(crate) struct RingCandidateIndex(ValidationEdgeIndex);
impl RingCandidateIndex {
    pub(crate) fn new(rings: &[Ring], budget: &mut WorkBudget) -> Result<Self> {
        use std::mem::size_of;
        let n = rings.len();
        let nodes = n.checked_mul(2).ok_or_else(allocation_overflow)?;
        let bytes = n
            .checked_mul(size_of::<RingBounds>() + size_of::<usize>())
            .and_then(|b| {
                nodes
                    .checked_mul(size_of::<ValidationEdgeNode>())
                    .and_then(|v| b.checked_add(v))
            })
            .ok_or_else(allocation_overflow)?;
        budget.charge(bytes as u64, n as u64)?;
        let mut index = ValidationEdgeIndex {
            boxes: Vec::new(),
            order: Vec::new(),
            nodes: Vec::new(),
        };
        index
            .boxes
            .try_reserve_exact(n)
            .map_err(|_| allocation_overflow())?;
        index
            .order
            .try_reserve_exact(n)
            .map_err(|_| allocation_overflow())?;
        index
            .nodes
            .try_reserve_exact(nodes)
            .map_err(|_| allocation_overflow())?;
        for (i, ring) in rings.iter().enumerate() {
            budget.charge(0, ring.points.len() as u64)?;
            if ring.points.is_empty() {
                return Err(error(
                    "collapsed_contour",
                    "Ring index needs actual points.",
                ));
            }
            index.boxes.push(RingBounds::new(ring));
            index.order.push(i);
        }
        if n > 0 {
            index.build(0, n, budget)?;
        }
        Ok(Self(index))
    }
    pub(crate) fn query(
        &self,
        ring: usize,
        candidates: &mut Vec<usize>,
        budget: &mut WorkBudget,
    ) -> Result<()> {
        self.0.query(self.0.boxes[ring], candidates, budget)
    }
    fn encloses(&self, outer: usize, inner: usize) -> bool {
        self.0.boxes[outer].encloses(&self.0.boxes[inner])
    }
}

/// Borrowed diagnostic view in original outer/owned-hole order. Bounds are
/// cached once after generated output has passed normalization and ownership
/// validation; selecting clips never rewrites the returned PolygonSet.
struct DiagnosticRing<'a> {
    ring: &'a Ring,
    bounds: RingBounds,
    outer: bool,
}

fn diagnostic_ring_bounds(ring: &Ring, budget: &mut WorkBudget) -> Result<RingBounds> {
    let first = *ring.points.first().ok_or_else(|| {
        error(
            "collapsed_contour",
            "Diagnostic input contains an empty ring.",
        )
    })?;
    let mut bounds = RingBounds {
        min: first,
        max: first,
    };
    for p in &ring.points {
        budget.charge(0, 1)?;
        bounds.min.x = bounds.min.x.min(p.x);
        bounds.min.y = bounds.min.y.min(p.y);
        bounds.max.x = bounds.max.x.max(p.x);
        bounds.max.y = bounds.max.y.max(p.y);
    }
    Ok(bounds)
}

fn diagnostic_output_bounds<'a>(
    polygons: &'a PolygonSet,
    budget: &mut WorkBudget,
) -> Result<Vec<DiagnosticRing<'a>>> {
    let mut count = 0usize;
    for region in &polygons.regions {
        budget.charge(0, 1)?;
        count = count
            .checked_add(1)
            .and_then(|n| n.checked_add(region.holes.len()))
            .ok_or_else(allocation_overflow)?;
    }
    budget.charge(
        (count as u64)
            .checked_add(4)
            .and_then(|n| n.checked_mul(4 * std::mem::size_of::<DiagnosticRing<'_>>() as u64))
            .ok_or_else(allocation_overflow)?,
        0,
    )?;
    let mut cached = Vec::new();
    cached
        .try_reserve_exact(count)
        .map_err(|_| allocation_overflow())?;
    for region in &polygons.regions {
        for (i, ring) in std::iter::once(&region.outer)
            .chain(region.holes.iter())
            .enumerate()
        {
            cached.push(DiagnosticRing {
                ring,
                bounds: diagnostic_ring_bounds(ring, budget)?,
                outer: i == 0,
            });
        }
    }
    Ok(cached)
}

/// A ring outside this guarded query has zero winding throughout the query.
/// Retain closed-box equality and the same four-tick construction neighborhood
/// as possible_rounded_contact. Enclosing rings necessarily overlap, even if
/// none of their edges crosses the query. Holes stay with their original owner;
/// nested islands enter as independent outer/owned-hole groups. No ring is
/// clipped, reversed or reparented, and original path order is retained.
fn diagnostic_clip_rings<'a>(
    cached: &[DiagnosticRing<'a>],
    query: &Ring,
    budget: &mut WorkBudget,
) -> Result<Vec<&'a Ring>> {
    let mut bounds = diagnostic_ring_bounds(query, budget)?;
    bounds.min.x = bounds
        .min
        .x
        .checked_sub(4)
        .ok_or_else(allocation_overflow)?;
    bounds.min.y = bounds
        .min
        .y
        .checked_sub(4)
        .ok_or_else(allocation_overflow)?;
    bounds.max.x = bounds
        .max
        .x
        .checked_add(4)
        .ok_or_else(allocation_overflow)?;
    bounds.max.y = bounds
        .max
        .y
        .checked_add(4)
        .ok_or_else(allocation_overflow)?;
    let mut selected = Vec::new();
    let mut keep_owner = false;
    for entry in cached {
        budget.charge(0, 1)?;
        if entry.outer {
            keep_owner = !entry.bounds.disjoint(&bounds);
        }
        if keep_owner && (entry.outer || !entry.bounds.disjoint(&bounds)) {
            budget.charge(4 * std::mem::size_of::<&Ring>() as u64, 1)?;
            selected.try_reserve(1).map_err(|_| allocation_overflow())?;
            selected.push(entry.ring);
        }
    }
    Ok(selected)
}

/// Called only after reserve_backend has covered these input path copies.
fn diagnostic_paths<'a>(
    rings: impl Iterator<Item = &'a Ring>,
    budget: &mut WorkBudget,
) -> Result<clipper2_rust::Paths64> {
    rings
        .map(|ring| {
            budget.charge(
                0,
                (ring.points.len() as u64)
                    .checked_add(1)
                    .ok_or_else(allocation_overflow)?,
            )?;
            Ok(ring
                .points
                .iter()
                .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                .collect())
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub outer: Ring,
    pub holes: Vec<Ring>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolygonSet {
    pub regions: Vec<Region>,
    pub quantum_mm: f64,
    pub boundary_error_bound_mm: f64,
    /// Exact vertex contacts between generated sibling holes or an island and
    /// its immediate containing hole. Source construction stays strict. Reopening rederives
    /// this sorted set and every topology predicate; the record is not authority.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated_hole_contacts: Vec<Point>,
}
#[derive(Debug, Clone, Copy)]
pub enum BooleanOp {
    Union,
    Intersection,
    Difference,
}
#[derive(Debug, Clone, Copy)]
pub enum OffsetJoin {
    Miter { limit: f64 },
    Square,
}
#[derive(Debug, Clone, Serialize)]
pub struct PolygonOperation {
    pub implementation: super::ImplementationIdentity,
    pub polygons: PolygonSet,
    pub input_components: usize,
    pub output_components: usize,
    pub input_holes: usize,
    pub output_holes: usize,
    /// Located input components with no positive-area intersection with output.
    pub vanished_input_components: Vec<usize>,
    pub split_input_components: Vec<usize>,
    /// (input region index, input hole index) whose empty domain disappeared.
    pub filled_input_holes: Vec<(usize, usize)>,
    pub boundary_error_bound_mm: f64,
    /// Bounded construction corrections apply only to generated backend output;
    /// accepted input contours always pass strict validation unchanged.
    pub generated_topology: super::GeneratedTopology,
    /// Boolean output has ancestry, not a fabricated exact source-face mapping.
    pub attribution: &'static str,
}

pub(crate) fn orient(a: Point, b: Point, c: Point) -> i128 {
    (b.x as i128 - a.x as i128) * (c.y as i128 - a.y as i128)
        - (b.y as i128 - a.y as i128) * (c.x as i128 - a.x as i128)
}
fn on_segment(p: Point, a: Point, b: Point) -> bool {
    orient(a, b, p) == 0
        && (a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x)
        && (a.y.min(b.y)..=a.y.max(b.y)).contains(&p.y)
}
pub(crate) fn touches(a: Point, b: Point, c: Point, d: Point) -> bool {
    let (p, q, r, s) = (
        orient(a, b, c),
        orient(a, b, d),
        orient(c, d, a),
        orient(c, d, b),
    );
    (p.signum() != q.signum() && r.signum() != s.signum() && p != 0 && q != 0 && r != 0 && s != 0)
        || on_segment(c, a, b)
        || on_segment(d, a, b)
        || on_segment(a, c, d)
        || on_segment(b, c, d)
}
pub(crate) fn area2(points: &[Point]) -> Result<i128> {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .try_fold(0i128, |sum, (a, b)| {
            sum.checked_add(a.x as i128 * b.y as i128 - a.y as i128 * b.x as i128)
                .ok_or_else(|| error("numeric_overflow", "Polygon area accumulation overflow."))
        })
}
/// -1 outside, 0 boundary, +1 inside; exact integer winding, no division.
pub(crate) fn contains(ring: &Ring, p: Point) -> i8 {
    let mut winding = 0i64;
    for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
        if on_segment(p, *a, *b) {
            return 0;
        }
        if a.y <= p.y && b.y > p.y && orient(*a, *b, p) > 0 {
            winding += 1;
        }
        if a.y > p.y && b.y <= p.y && orient(*a, *b, p) < 0 {
            winding -= 1;
        }
    }
    if winding == 0 { -1 } else { 1 }
}

/// Same exact winding predicate at a rational edge midpoint. Query numerators
/// use denominator two; no point is snapped to the integer working grid and no
/// source coordinate moves. Callers have checked the <=1e9 coordinate range.
pub(crate) fn contains_edge_midpoint(ring: &Ring, start: Point, end: Point) -> i8 {
    let x2 = i128::from(start.x) + i128::from(end.x);
    let y2 = i128::from(start.y) + i128::from(end.y);
    let mut winding = 0i64;
    for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
        let (ax2, ay2, bx2, by2) = (
            2 * i128::from(a.x),
            2 * i128::from(a.y),
            2 * i128::from(b.x),
            2 * i128::from(b.y),
        );
        let cross = (i128::from(b.x) - i128::from(a.x)) * (y2 - ay2)
            - (i128::from(b.y) - i128::from(a.y)) * (x2 - ax2);
        if cross == 0
            && (ax2.min(bx2)..=ax2.max(bx2)).contains(&x2)
            && (ay2.min(by2)..=ay2.max(by2)).contains(&y2)
        {
            return 0;
        }
        if ay2 <= y2 && by2 > y2 && cross > 0 {
            winding += 1;
        }
        if ay2 > y2 && by2 <= y2 && cross < 0 {
            winding -= 1;
        }
    }
    if winding == 0 { -1 } else { 1 }
}

/// A non-boundary witness for an entire ring. Vertices alone are insufficient:
/// a polygon inscribed through another polygon's vertices can have every vertex
/// on its boundary while its edge interiors lie inside. Contact/intersection
/// validation, including rejection of mixed arcs through shared vertices, is
/// still required before treating this witness as containment.
pub(crate) fn containment_side(inner: &Ring, outer: &Ring, budget: &mut WorkBudget) -> Result<i8> {
    for &point in &inner.points {
        budget.charge(0, outer.points.len() as u64)?;
        let side = contains(outer, point);
        if side != 0 {
            return Ok(side);
        }
    }
    for (&a, &b) in inner.points.iter().zip(inner.points.iter().cycle().skip(1)) {
        budget.charge(0, outer.points.len() as u64)?;
        let side = contains_edge_midpoint(outer, a, b);
        if side != 0 {
            return Ok(side);
        }
    }
    Ok(0)
}

/// Shared vertices can be crossings even when no pair of open edges crosses.
/// Once all edge contacts are known to be endpoint-only, each open edge lies
/// wholly inside or outside the other ring. All exact midpoints must agree;
/// otherwise two purported components have overlapping interiors. A wholly
/// nested positive ring is left for the normal parent/orientation check.
fn check_shared_endpoint_arcs(inner: &Ring, outer: &Ring, budget: &mut WorkBudget) -> Result<i8> {
    let mut side = None;
    for (&a, &b) in inner.points.iter().zip(inner.points.iter().cycle().skip(1)) {
        budget.charge(0, outer.points.len() as u64)?;
        let current = contains_edge_midpoint(outer, a, b);
        if current == 0 || side.is_some_and(|previous| previous != current) {
            return Err(error(
                "touching_contours",
                "Contours cross through shared vertices or retain an unresolved boundary arc; explicit composition is required.",
            ));
        }
        side = Some(current);
    }
    Ok(side.unwrap_or(0))
}
// Pairwise disjoint holes can still enclose disconnected material when their
// point contacts form a cycle. Use the BIPARTITE incidence graph: each hole and
// each exact contact is a node, with one edge per distinct (hole, point). Thus
// several holes at one point form a star, not a false pairwise-hole cycle.
// This is only a connectivity gate after the geometric/parent proofs; no walk
// is split, filled, perturbed or reoriented to obtain an accepted Region.
fn validate_hole_contact_forest(
    incidences: &mut Vec<(Point, usize)>,
    ring_count: usize,
    budget: &mut WorkBudget,
) -> Result<()> {
    if incidences.is_empty() {
        return budget.checkpoint();
    }
    let n = incidences.len();
    budget.charge(
        0,
        (n as u64)
            .checked_mul(u64::from(n.ilog2()) + 2)
            .ok_or_else(allocation_overflow)?,
    )?;
    incidences.sort_unstable();
    incidences.dedup(); // remove repeated observations of the SAME graph edge
    let points = incidences
        .iter()
        .enumerate()
        .filter(|(i, (p, _))| *i == 0 || incidences[*i - 1].0 != *p)
        .count();
    let nodes = ring_count
        .checked_add(points)
        .ok_or_else(allocation_overflow)?;
    budget.charge(
        (nodes as u64)
            .checked_mul((std::mem::size_of::<usize>() + std::mem::size_of::<u8>()) as u64)
            .ok_or_else(allocation_overflow)?,
        nodes as u64,
    )?;
    let mut parent = Vec::new();
    parent
        .try_reserve_exact(nodes)
        .map_err(|_| allocation_overflow())?;
    parent.extend(0..nodes);
    let mut rank = Vec::new();
    rank.try_reserve_exact(nodes)
        .map_err(|_| allocation_overflow())?;
    rank.resize(nodes, 0u8);
    // Union by rank gives logarithmic depth; every traversed link is charged.
    fn root(parent: &[usize], mut node: usize, budget: &mut WorkBudget) -> Result<usize> {
        loop {
            budget.charge(0, 1)?;
            if parent[node] == node {
                return Ok(node);
            }
            node = parent[node];
        }
    }
    let mut point = None;
    let mut point_node = ring_count;
    for &(p, hole) in incidences.iter() {
        budget.charge(0, 1)?;
        if hole >= ring_count {
            return Err(error(
                "touching_contours",
                "Invalid generated hole incidence index.",
            ));
        }
        if point.is_some_and(|previous| previous != p) {
            point_node = point_node.checked_add(1).ok_or_else(allocation_overflow)?;
        }
        point = Some(p);
        let mut a = root(&parent, hole, budget)?;
        let mut b = root(&parent, point_node, budget)?;
        if a == b {
            return Err(error(
                "touching_contours",
                format!(
                    "Generated hole/contact incidence cycle at {p:?}, hole ring {hole}; one Region cannot hide disconnected material. No boundary walk changed."
                ),
            ));
        }
        // Stable ID breaks equal-rank ties without depending on allocation order.
        if rank[a] < rank[b] || (rank[a] == rank[b] && a > b) {
            std::mem::swap(&mut a, &mut b);
        }
        parent[b] = a;
        if rank[a] == rank[b] {
            rank[a] = rank[a].checked_add(1).ok_or_else(allocation_overflow)?;
        }
    }
    budget.checkpoint()
}

#[cfg_attr(not(test), allow(dead_code))]
fn canonical_with_contacts(ring: Ring, protected: &[Point]) -> Ring {
    canonicalize(ring, protected, &[])
}
/// Canonical ring: exactly collinear vertices removed, then rotated to start
/// at its lexicographic minimum. Section provenance is kept independently on
/// the unsimplified attributed segments.
///
/// With generated hole contacts every original vertex is retained (a collinear
/// contact vertex must not disappear into an edge on reopening); rotation alone
/// is canonical. Otherwise a vertex is removed iff it lies exactly on the
/// segment between its neighbours and is not an endpoint contact with another
/// ring (`contact_points`, sorted): removing such a vertex would turn an
/// admitted vertex contact into a vertex-on-edge contact that the same
/// validation refuses on reopening. For a validated simple ring every
/// collinear vertex lies between its original neighbours, so one linear pass
/// reaches the same fixpoint as removing one collinear vertex at a time.
fn canonicalize(mut ring: Ring, hole_contacts: &[Point], contact_points: &[Point]) -> Ring {
    let n = ring.points.len();
    if hole_contacts.is_empty() && n > 3 {
        let kept: Vec<Point> = (0..n)
            .filter(|&i| {
                let (prev, cur, next) = (
                    ring.points[(i + n - 1) % n],
                    ring.points[i],
                    ring.points[(i + 1) % n],
                );
                !on_segment(cur, prev, next) || contact_points.binary_search(&cur).is_ok()
            })
            .map(|i| ring.points[i])
            .collect();
        if kept.len() >= 3 {
            ring.points = kept;
        }
    }
    if let Some((index, _)) = ring.points.iter().enumerate().min_by_key(|(_, p)| **p) {
        ring.points.rotate_left(index);
    }
    ring
}
impl PolygonSet {
    /// Nominal closed round strokes around the supplied integer centerlines.
    /// Uses pinned Positive stroke cleanup, then a planned union of capped
    /// chains if one cleanup arena cannot be admitted. Returns a construction
    /// bound in mm, including every union. The caller adds inherited centerline error
    /// and its nominal-radius quantization. No source topology is repaired here.
    /// `None` means this construction cannot certify its numerical preconditions;
    /// invalid inputs, cancellation and exhausted resources are always errors.
    pub fn stroke_joined_round_paths(
        paths: &clipper2_rust::Paths64,
        radius_ticks: i64,
        arc_tolerance_ticks: f64,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<Option<(clipper2_rust::Paths64, f64)>> {
        budget.temporary(|budget| {
            let q = Quantizer::new(policy)?;
            if radius_ticks <= 0 || !arc_tolerance_ticks.is_finite() || arc_tolerance_ticks <= 0. {
                return Err(error(
                    "stroke_input",
                    "A positive radius and finite positive arc tolerance are required.",
                ));
            }
            if radius_ticks > policy.max_coordinate_ticks {
                return Err(error(
                    "coordinate_range",
                    "Stroke radius exceeds the working range.",
                ));
            }
            let mut points = 0u64;
            let mut largest_coordinate = 0u64;
            // Finish input validation before any numerical fallback. An unsupported
            // early join must not conceal a later invalid coordinate or path.
            for path in paths {
                budget.charge(0, 1)?;
                if path.len() < 3 {
                    return Err(error(
                        "stroke_input",
                        "Closed stroke paths require at least three vertices.",
                    ));
                }
                points = points
                    .checked_add(path.len() as u64)
                    .ok_or_else(allocation_overflow)?;
                for (i, p) in path.iter().enumerate() {
                    budget.charge(0, 1)?;
                    q.check_point(Point { x: p.x, y: p.y })?;
                    if *p == path[(i + 1) % path.len()] {
                        return Err(error(
                            "stroke_input",
                            "Closed stroke paths must not repeat adjacent or closing vertices.",
                        ));
                    }
                    largest_coordinate = largest_coordinate
                        .max(p.x.unsigned_abs())
                        .max(p.y.unsigned_abs());
                }
            }
            if paths.is_empty() {
                return Ok((Some((Vec::new(), 0.)), 0));
            }
            let Some(certificate) = joined_round_certificate(
                paths,
                radius_ticks,
                arc_tolerance_ticks,
                largest_coordinate,
                budget,
            )?
            else {
                return Ok((None, 0));
            };
            // Point rounding plus floating construction drift is the only
            // expansion beyond the exact radius. Integer range is never clamped.
            let expansion = radius_ticks as f64 + certificate.float_error_ticks + 1.;
            if largest_coordinate as f64 + expansion > policy.max_coordinate_ticks as f64 {
                return Err(error(
                    "coordinate_range",
                    "Round stroke envelope exceeds the working range.",
                ));
            }
            if !policy.quantum_mm.is_normal() {
                return Ok((None, 0));
            }
            let construction_error = (((certificate.arc_error_ticks
                + certificate.float_error_ticks)
                * policy.quantum_mm
                + q.rounding_bound_mm()
                + 2. * policy.quantum_mm)
                * (1. + 16. * f64::EPSILON))
                .next_up();
            if !construction_error.is_finite() || construction_error > policy.max_boundary_error_mm
            {
                return Ok((None, 0));
            }
            if let Some(output) =
                try_closed_round_stroke(paths, points, radius_ticks, &certificate, policy, budget)?
            {
                let retained = paths_capacity_bytes(&output)?;
                return Ok((Some((output, construction_error)), retained));
            }
            let Some((cap_points, cap_float_error)) = certificate.caps else {
                return Ok((None, 0));
            };
            let float_error = certificate.float_error_ticks.max(cap_float_error);
            if largest_coordinate as f64 + radius_ticks as f64 + float_error + 1.
                > policy.max_coordinate_ticks as f64
            {
                return Err(error(
                    "coordinate_range",
                    "Round-chain cap envelope exceeds the working range.",
                ));
            }
            let open_error = (((certificate.arc_error_ticks + float_error) * policy.quantum_mm
                + q.rounding_bound_mm()
                + 2. * policy.quantum_mm)
                * (1. + 16. * f64::EPSILON))
                .next_up();
            let mut maximum_edges = 0usize;
            for path in paths {
                budget.charge(0, 1)?;
                maximum_edges = maximum_edges.max(path.len());
            }
            let levels = |n: usize| usize::BITS - (n - 1).leading_zeros();
            // Even a one-segment leaf must fit the global numerical allowance.
            // This precondition is assessed before any chain backend executes.
            let depth = levels(paths.len()) + levels(maximum_edges);
            let maximum_error = (open_error + 2. * policy.quantum_mm * f64::from(depth))
                * (1. + 128. * f64::EPSILON);
            if !maximum_error.is_finite() || maximum_error > policy.max_boundary_error_mm {
                return Ok((None, 0));
            }
            let plan = RoundChainPlan {
                certificate: &certificate,
                radius: radius_ticks,
                policy,
                cap_points,
                error_mm: open_error,
            };
            let output = plan.path_set(paths, budget)?;
            let retained = paths_capacity_bytes(&output.0)?;
            Ok((Some(output), retained))
        })
    }

    /// Compose generated closed paths with a scoped backend arena. Inputs stay
    /// owned/charged by the caller; every escaping output Vec capacity is charged
    /// after the backend and its input copies have been destroyed.
    pub(crate) fn union_generated_paths(
        paths: &clipper2_rust::Paths64,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<clipper2_rust::Paths64> {
        budget.temporary(|budget| {
            Self::reserve_union_paths(paths, policy, budget).map_err(|mut failure| {
                failure.message = format!(
                    "Generated-set union ({} paths): {}",
                    paths.len(),
                    failure.message
                );
                failure
            })?;
            let output = execute_backend(budget, |meter| {
                clipper2_rust::boolean_op_64_budgeted(
                    clipper2_rust::ClipType::Union,
                    clipper2_rust::FillRule::NonZero,
                    paths,
                    &Vec::new(),
                    meter,
                )
            })?;
            let retained = paths_capacity_bytes(&output)?;
            Ok((output, retained))
        })
    }

    /// Union two independently filled generated sets. Each child's NonZero
    /// winding is evaluated separately: concatenating the children as a single
    /// subject would let opposite raw windings cancel in their overlap. Raw
    /// intermediate contours are not asserted to be canonical printable rings.
    pub(crate) fn union_generated_pair_paths(
        left: &clipper2_rust::Paths64,
        right: &clipper2_rust::Paths64,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<clipper2_rust::Paths64> {
        budget.temporary(|budget| {
            // One joint reservation includes contacts between the two sets.
            // Reserving each operand separately would miss those intersections.
            Self::reserve_actual_path_iter(left.iter().chain(right.iter()), policy, budget, false)
                .map_err(|mut failure| {
                    failure.message = format!(
                        "Generated-pair union ({} left paths, {} right paths): {}",
                        left.len(),
                        right.len(),
                        failure.message
                    );
                    failure
                })?;
            let output = execute_backend(budget, |meter| {
                clipper2_rust::boolean_op_64_budgeted(
                    clipper2_rust::ClipType::Union,
                    clipper2_rust::FillRule::NonZero,
                    left,
                    right,
                    meter,
                )
            })?;
            let retained = paths_capacity_bytes(&output)?;
            Ok((output, retained))
        })
    }

    /// Reserve the pinned closed-path Boolean backend for already generated
    /// paths, including their actual edge contacts. Call immediately before the
    /// union; generating and retaining the input paths needs its own allowance.
    /// Overlap/self-contact is permitted here because composition is the caller's
    /// intent. This checks range and resource bounds, not printable topology.
    pub(crate) fn reserve_union_paths(
        paths: &clipper2_rust::Paths64,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<()> {
        Self::reserve_actual_paths(paths, policy, budget, true)
    }
    fn reserve_actual_paths(
        paths: &clipper2_rust::Paths64,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
        require_closed_ring: bool,
    ) -> Result<()> {
        Self::reserve_actual_path_iter(paths.iter(), policy, budget, require_closed_ring)
    }
    fn reserve_actual_path_iter<'a>(
        paths: impl Iterator<Item = &'a clipper2_rust::Path64> + Clone,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
        require_closed_ring: bool,
    ) -> Result<()> {
        Self::actual_path_demand(paths, policy, budget, require_closed_ring)?.reserve(budget)
    }
    fn actual_path_demand<'a>(
        paths: impl Iterator<Item = &'a clipper2_rust::Path64> + Clone,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
        require_closed_ring: bool,
    ) -> Result<BackendDemand> {
        let q = Quantizer::new(policy)?;
        let mut count = 0usize;
        for path in paths.clone() {
            budget.charge(0, 1)?;
            if require_closed_ring && path.len() < 3 {
                return Err(error(
                    "collapsed_contour",
                    "Generated closed backend paths need at least three vertices.",
                ));
            }
            count = count
                .checked_add(path.len())
                .ok_or_else(allocation_overflow)?;
            for p in path {
                budget.charge(0, 1)?;
                q.check_point(Point { x: p.x, y: p.y })?;
            }
        }
        let mut vertex_base = 0;
        edge_demand(
            count,
            paths.flat_map(move |path| {
                let base = vertex_base;
                vertex_base += path.len(); // the total was checked above
                (0..path.len()).map(move |i| {
                    let next = (i + 1) % path.len();
                    let (a, b) = (path[i], path[next]);
                    (
                        Point { x: a.x, y: a.y },
                        Point { x: b.x, y: b.y },
                        [base + i, base + next],
                    )
                })
            }),
            0,
            1,
            budget,
        )
    }

    pub fn empty() -> Self {
        Self {
            regions: vec![],
            quantum_mm: AccuracyPolicy::default().quantum_mm,
            boundary_error_bound_mm: 0.,
            generated_hole_contacts: vec![],
        }
    }
    pub fn rings(&self) -> impl Iterator<Item = &Ring> {
        self.regions
            .iter()
            .flat_map(|r| std::iter::once(&r.outer).chain(r.holes.iter()))
    }
    pub fn area_mm2(&self, policy: &AccuracyPolicy) -> Result<f64> {
        if self.quantum_mm != policy.quantum_mm {
            return Err(error(
                "numeric_policy",
                "Polygon units differ from the requested quantum.",
            ));
        }
        let sum = self.rings().try_fold(0i128, |sum, r| {
            sum.checked_add(area2(&r.points)?)
                .ok_or_else(|| error("numeric_overflow", "Polygon set area overflow."))
        })?;
        Ok(sum as f64 * policy.quantum_mm.powi(2) / 2.)
    }
    pub fn contains_point(&self, p: Point) -> bool {
        self.regions
            .iter()
            .any(|r| contains(&r.outer, p) >= 0 && r.holes.iter().all(|h| contains(h, p) < 0))
    }
    pub(crate) fn retained_bytes(&self) -> Result<u64> {
        let mut total = (self.regions.capacity() as u64)
            .checked_mul(std::mem::size_of::<Region>() as u64)
            .and_then(|n| {
                n.checked_add(
                    (self.generated_hole_contacts.capacity() as u64)
                        .checked_mul(std::mem::size_of::<Point>() as u64)?,
                )
            })
            .ok_or_else(allocation_overflow)?;
        for region in &self.regions {
            total = total
                .checked_add(
                    (region.holes.capacity() as u64)
                        .checked_mul(std::mem::size_of::<Ring>() as u64)
                        .ok_or_else(allocation_overflow)?,
                )
                .ok_or_else(allocation_overflow)?;
            for ring in std::iter::once(&region.outer).chain(region.holes.iter()) {
                total = total
                    .checked_add(
                        (ring.points.capacity() as u64)
                            .checked_mul(std::mem::size_of::<Point>() as u64)
                            .ok_or_else(allocation_overflow)?,
                    )
                    .ok_or_else(allocation_overflow)?;
            }
        }
        Ok(total)
    }
    pub fn from_rings(
        rings: Vec<Ring>,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<Self> {
        Self::from_rings_inner(rings, policy, budget, false).map(|(set, _)| set)
    }
    /// Generated NonZero domains can have two otherwise disjoint holes meet at
    /// an exact vertex, or an island can touch its immediately containing hole.
    /// Admit only these proved representations, never a crossing, shared edge,
    /// a hole touching its containing outer, or a nested/overlapping hole pair.
    pub(crate) fn from_generated_rings(
        rings: Vec<Ring>,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<Self> {
        Self::from_rings_inner(rings, policy, budget, true).map(|(set, _)| set)
    }
    /// Validated set plus the sorted endpoint contact points between rings.
    fn from_rings_inner(
        rings: Vec<Ring>,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
        generated: bool,
    ) -> Result<(Self, Vec<Point>)> {
        let profiling = std::env::var_os("FSLICER_PROFILE_MESH").map(|_| std::time::Instant::now());
        let q = Quantizer::new(policy)?;
        let count = rings.iter().try_fold(0u64, |n, r| {
            n.checked_add(r.points.len() as u64)
                .ok_or_else(allocation_overflow)
        })?;
        profile_rings(profiling.as_ref(), "input", rings.len(), count);
        budget.charge(
            count
                .checked_mul(64)
                .ok_or_else(|| error("resource_budget", "Ring allocation overflow."))?,
            count,
        )?;
        let mut areas = Vec::new();
        let mut parents: Vec<Option<usize>> = Vec::new();
        let mut hole_contacts = Vec::new();
        let mut contact_points: Vec<Point> = Vec::new();
        // These indices/bounds/query buffers do not escape validation. Retained
        // ring metadata and the output copies remain covered by the charge above.
        budget.temporary(|budget| {
            let max_edges = rings.iter().map(|r| r.points.len()).max().unwrap_or(0);
            let scratch_bytes = rings.len().checked_mul(std::mem::size_of::<ValidationEdgeIndex>())
                .and_then(|n| max_edges.checked_mul(2 * std::mem::size_of::<usize>()).and_then(|m| n.checked_add(m)))
                .ok_or_else(allocation_overflow)?;
            budget.charge(scratch_bytes as u64, rings.len() as u64)?;
            let mut indexes = Vec::new();
            indexes.try_reserve_exact(rings.len()).map_err(|_| allocation_overflow())?;
            let mut candidates = Vec::new();
            candidates.try_reserve_exact(max_edges).map_err(|_| allocation_overflow())?;
            let mut edges_near = Vec::new();
            edges_near.try_reserve_exact(max_edges).map_err(|_| allocation_overflow())?;
            for ring in &rings {
                let n = ring.points.len();
                if n < 3 {
                    return Err(error(
                        "collapsed_contour",
                        "A closed ring needs at least three distinct vertices.",
                    ));
                }
                for p in &ring.points {
                    q.check_point(*p)?;
                }
                let index = ValidationEdgeIndex::new(ring, budget)?;
                for i in 0..n {
                    if ring.points[i] == ring.points[(i + 1) % n] {
                        return Err(error("collapsed_edge", "Zero-length polygon edge."));
                    }
                    index.query(index.boxes[i], &mut candidates, budget)?;
                    budget.charge(0, candidates.len() as u64)?;
                    for &j in &candidates {
                        if j <= i || (i + 1) % n == j || (j + 1) % n == i {
                            continue;
                        }
                        if touches(
                            ring.points[i],
                            ring.points[(i + 1) % n],
                            ring.points[j],
                            ring.points[(j + 1) % n],
                        ) {
                            return Err(error(
                                "self_intersecting_contour",
                                format!(
                                    "Ring crosses or touches itself at edges {i} {:?}->{:?} and {j} {:?}->{:?}; no polygon repair applied.",
                                    ring.points[i],
                                    ring.points[(i + 1) % n],
                                    ring.points[j],
                                    ring.points[(j + 1) % n]
                                ),
                            ));
                        }
                    }
                }
                let a = area2(&ring.points)?;
                if a == 0 {
                    return Err(error(
                        "collapsed_contour",
                        "Zero-area contour cannot become a printable region.",
                    ));
                }
                areas.push(a);
                indexes.push(index);
            }
            profile_rings(
                profiling.as_ref(),
                "self_validation_complete",
                rings.len(),
                count,
            );
            // Every ring now has >=3 validated points. Its area/parent metadata
            // fits the retained per-point allowance even for malformed input lists
            // containing many empty rings (which must fail before this allocation).
            parents.try_reserve_exact(rings.len()).map_err(|_| allocation_overflow())?;
            parents.resize(rings.len(), None);
            let ring_index = RingCandidateIndex::new(&rings, budget)?;
            budget.charge((rings.len() as u64).checked_mul(std::mem::size_of::<usize>() as u64).ok_or_else(allocation_overflow)?, 0)?;
            let mut ring_candidates = Vec::new();
            ring_candidates.try_reserve_exact(rings.len()).map_err(|_| allocation_overflow())?;
            let mut sibling_pairs = Vec::new();
            let mut island_pairs = Vec::new();
            let mut hole_incidences = Vec::new();
            for i in 0..rings.len() {
                ring_index.query(i, &mut ring_candidates, budget)?;
                for &j in ring_candidates.iter().filter(|&&j| j > i) {
                    budget.charge(0, 1)?;
                    let mut shared_endpoint_contact = false;
                    // Only edges of ring i whose boxes meet ring j's bounds can
                    // have candidates in ring j; they come back ascending, so
                    // the first reported contact is the exhaustive loop's.
                    indexes[i].query(ring_index.0.boxes[j], &mut edges_near, budget)?;
                    for &a in &edges_near {
                        indexes[j].query(indexes[i].boxes[a], &mut candidates, budget)?;
                        budget.charge(0, candidates.len() as u64)?;
                        for &b in &candidates {
                            let (p, q) = (
                                rings[i].points[a],
                                rings[i].points[(a + 1) % rings[i].points.len()],
                            );
                            let (r, s) = (
                                rings[j].points[b],
                                rings[j].points[(b + 1) % rings[j].points.len()],
                            );
                            // Source holes stay strict. Generated sibling-hole
                            // and island/hole contacts need endpoint-only edges,
                            // exact open-arc sides and the parent proofs below.
                            if touches(p, q, r, s) {
                                let shared = (p == r || p == s || q == r || q == s)
                                    && ![(p, r, s), (q, r, s), (r, p, q), (s, p, q)]
                                        .iter()
                                        .any(|&(v, a, b)| v != a && v != b && on_segment(v, a, b))
                                    && !((p == r && q == s) || (p == s && q == r));
                                let hole_contact = generated && (areas[i] < 0 || areas[j] < 0);
                                if !shared || ((areas[i] < 0 || areas[j] < 0) && !hole_contact) {
                                    return Err(error(
                                        "touching_contours",
                                        format!(
                                            "Crossing/shared-edge contours or a hole touching another boundary require explicit composition. Rings {i} (area2 {}) and {j} (area2 {}), edges {a} {p:?}->{q:?} and {b} {r:?}->{s:?}; shared_endpoint_only={shared}.",
                                            areas[i], areas[j]
                                        ),
                                    ));
                                }
                                if hole_contact {
                                    // Growth and exact contact storage are charged
                                    // before allocation. Deduplication is later;
                                    // spare escaping slots remain accounted.
                                    budget.charge(128, 1)?;
                                    let contact = if p == r || p == s { p } else { q };
                                    hole_contacts.push(contact);
                                    // Two (Point, usize) slots; cumulative 256 bytes
                                    // also covers moving Vec growth before sorting.
                                    budget.charge(256, 1)?;
                                    hole_incidences.extend([(contact, i), (contact, j)]);
                                }
                                // Endpoint contacts are kept through collinear
                                // canonicalization (see `canonicalize`).
                                for v in [p, q] {
                                    if v == r || v == s {
                                        budget.charge(16, 1)?;
                                        contact_points.push(v);
                                    }
                                }
                                shared_endpoint_contact = true;
                            }
                        }
                    }
                    if shared_endpoint_contact {
                        let a = check_shared_endpoint_arcs(&rings[i], &rings[j], budget)?;
                        let b = check_shared_endpoint_arcs(&rings[j], &rings[i], budget)?;
                        if areas[i] < 0 && areas[j] < 0 {
                            if a != -1 || b != -1 {
                                return Err(error("touching_contours", "Generated contacting holes must have disjoint interiors on every open edge."));
                            }
                            budget.charge(128, 1)?;
                            sibling_pairs.push((i, j));
                        } else if areas[i] < 0 || areas[j] < 0 {
                            let (island, hole, inside, outside) = if areas[i] > 0 {
                                (i, j, a, b)
                            } else { (j, i, b, a) };
                            if !generated || inside != 1 || outside != -1 {
                                return Err(error("touching_contours", "Generated island contact requires every open island edge inside its hole; a hole cannot touch its containing outer."));
                            }
                            budget.charge(128, 1)?;
                            island_pairs.push((island, hole));
                        }
                    }
                }
                budget.charge(0, ring_candidates.len() as u64)?;
                for &j in &ring_candidates {
                    if i == j {
                        continue;
                    }
                    // Rings have already passed contact checks. If j contains i,
                    // every extremum of i must lie inside j's closed bounds.
                    if !ring_index.encloses(j, i) {
                        continue;
                    }
                    let side = containment_side(&rings[i], &rings[j], budget)?;
                    if side > 0
                        && (parents[i].is_none() || areas[j].abs() < areas[parents[i].unwrap()].abs())
                    {
                        parents[i] = Some(j);
                    }
                }
            }
            for (i, j) in sibling_pairs {
                budget.charge(0, 1)?;
                if parents[i].is_none() || parents[i] != parents[j]
                    || areas[parents[i].unwrap()] <= 0
                {
                    return Err(error("touching_contours", "Generated contacting holes need the same immediate positive parent."));
                }
            }
            for (island, hole) in island_pairs {
                budget.charge(0, 1)?;
                if parents[island] != Some(hole) || parents[hole].is_none()
                    || areas[parents[hole].unwrap()] <= 0 {
                    return Err(error("touching_contours", "Generated island contact needs its immediate negative parent and that hole's positive parent."));
                }
            }
            validate_hole_contact_forest(&mut hole_incidences, rings.len(), budget)?;
            profile_rings(
                profiling.as_ref(),
                "inter_ring_parents_complete",
                rings.len(),
                count,
            );
            let retained = ((hole_contacts.capacity() + contact_points.capacity()) as u64)
                .checked_mul(std::mem::size_of::<Point>() as u64)
                .ok_or_else(allocation_overflow)?;
            Ok(((), retained))
        })?;
        contact_points.sort_unstable();
        contact_points.dedup();
        budget.charge(
            0,
            (hole_contacts.len() as u64)
                .checked_mul(u64::from(hole_contacts.len().max(1).ilog2()) + 1)
                .ok_or_else(allocation_overflow)?,
        )?;
        hole_contacts.sort_unstable();
        hole_contacts.dedup();
        for i in 0..rings.len() {
            let mut depth = 0;
            let mut parent = parents[i];
            while let Some(j) = parent {
                depth += 1;
                if depth > rings.len() {
                    return Err(error("containment_cycle", "Invalid containment graph."));
                }
                parent = parents[j];
            }
            if (depth % 2 == 0) != (areas[i] > 0) {
                return Err(error(
                    "contour_orientation",
                    "Outer rings must be CCW and holes CW; source orientation is not silently flipped.",
                ));
            }
        }
        let mut regions = Vec::new();
        for (i, ring) in rings.iter().enumerate().filter(|(i, _)| areas[*i] > 0) {
            let mut holes = rings
                .iter()
                .enumerate()
                .filter(|(j, _)| parents[*j] == Some(i) && areas[*j] < 0)
                .map(|(_, r)| canonicalize(r.clone(), &hole_contacts, &contact_points))
                .collect::<Vec<_>>();
            holes.sort_by(|a, b| a.points.cmp(&b.points));
            regions.push(Region {
                outer: canonicalize(ring.clone(), &hole_contacts, &contact_points),
                holes,
            });
        }
        regions.sort_by(|a, b| a.outer.points.cmp(&b.outer.points));
        profile_rings(profiling.as_ref(), "end", rings.len(), count);
        Ok((
            Self {
                regions,
                quantum_mm: policy.quantum_mm,
                boundary_error_bound_mm: 0.,
                generated_hole_contacts: hole_contacts,
            },
            contact_points,
        ))
    }
    fn paths(&self) -> clipper2_rust::Paths64 {
        self.rings()
            .map(|r| {
                r.points
                    .iter()
                    .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                    .collect()
            })
            .collect()
    }
    /// Check geometry, containment ownership and numerical policy without
    /// invoking a Boolean or offset operation on the accepted coordinates.
    pub fn validate(&self, policy: &AccuracyPolicy, budget: &mut WorkBudget) -> Result<()> {
        budget.temporary(|budget| {
            self.validate_inner(policy, budget)?;
            Ok(((), 0))
        })
    }
    /// Strict source/section intake. A serialized generated-contact record must
    /// never opt accepted source geometry into the generated representation.
    pub fn validate_source(&self, policy: &AccuracyPolicy, budget: &mut WorkBudget) -> Result<()> {
        budget.checkpoint()?;
        if !self.generated_hole_contacts.is_empty() {
            return Err(error(
                "source_generated_contacts",
                "Source polygons cannot carry generated hole-contact authorization.",
            ));
        }
        self.validate(policy, budget)
    }
    /// Select one actual region, independently rederiving only its applicable
    /// contact records. Global contacts must not be copied into a subset.
    pub fn select_region(
        &self,
        index: usize,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<Self> {
        let region = self
            .regions
            .get(index)
            .ok_or_else(|| error("region_selection", "Selected region is absent."))?;
        budget.temporary(|budget| {
            self.validate(policy, budget)?;
            let count = std::iter::once(&region.outer)
                .chain(&region.holes)
                .try_fold(0u64, |n, r| {
                    n.checked_add(r.points.len() as u64)
                        .ok_or_else(allocation_overflow)
                })?;
            budget.charge(
                count
                    .checked_mul(16)
                    .and_then(|n| {
                        n.checked_add(
                            ((region.holes.len() + 1) as u64)
                                .checked_mul(std::mem::size_of::<Ring>() as u64)?,
                        )
                    })
                    .ok_or_else(allocation_overflow)?,
                count,
            )?;
            let rings = std::iter::once(&region.outer)
                .chain(&region.holes)
                .cloned()
                .collect();
            let mut selected = if self.generated_hole_contacts.is_empty() {
                Self::from_rings(rings, policy, budget)?
            } else {
                Self::from_generated_rings(rings, policy, budget)?
            };
            selected.boundary_error_bound_mm = self.boundary_error_bound_mm;
            let retained = selected.retained_bytes()?;
            Ok((selected, retained))
        })
    }
    fn validate_inner(&self, policy: &AccuracyPolicy, budget: &mut WorkBudget) -> Result<()> {
        if self.quantum_mm != policy.quantum_mm
            || !self.boundary_error_bound_mm.is_finite()
            || self.boundary_error_bound_mm < 0.
            || self.boundary_error_bound_mm > policy.max_boundary_error_mm
        {
            return Err(error(
                "numeric_uncertainty",
                "Polygon units or accumulated error disagree with the requested policy.",
            ));
        }
        let count = self.rings().try_fold(0u64, |n, ring| {
            n.checked_add(ring.points.len() as u64)
                .ok_or_else(allocation_overflow)
        })?;
        let rings = self.rings().count() as u64;
        budget.charge(
            count
                .checked_mul(32)
                .and_then(|bytes| {
                    rings
                        .checked_mul(96)
                        .and_then(|headers| bytes.checked_add(headers))
                })
                .ok_or_else(allocation_overflow)?,
            count,
        )?;
        if self.generated_hole_contacts.len() as u64 > count {
            return Err(error(
                "generated_contact_mismatch",
                "Generated contact count exceeds actual vertices.",
            ));
        }
        let (checked, contact_points) = Self::from_rings_inner(
            self.rings().cloned().collect(),
            policy,
            budget,
            !self.generated_hole_contacts.is_empty(),
        )?;
        if checked.generated_hole_contacts != self.generated_hole_contacts {
            return Err(error(
                "generated_contact_mismatch",
                "Generated hole contacts differ from independent geometric validation.",
            ));
        }
        if checked.regions.len() != self.regions.len()
            || checked.rings().count() != self.rings().count()
        {
            return Err(error(
                "hole_ownership",
                "PolygonSet hole ownership disagrees with containment.",
            ));
        }
        for r in &self.regions {
            let count =
                r.outer.points.len() + r.holes.iter().map(|h| h.points.len()).sum::<usize>();
            budget.charge(
                (count as u64)
                    .checked_mul(32)
                    .ok_or_else(allocation_overflow)?,
                count as u64,
            )?;
            let outer = canonicalize(
                r.outer.clone(),
                &self.generated_hole_contacts,
                &contact_points,
            );
            let expected = checked
                .regions
                .iter()
                .find(|candidate| candidate.outer == outer)
                .ok_or_else(|| {
                    error(
                        "hole_ownership",
                        "Declared outer ring disagrees with containment.",
                    )
                })?;
            let mut holes: Vec<_> = r
                .holes
                .iter()
                .cloned()
                .map(|r| canonicalize(r, &self.generated_hole_contacts, &contact_points))
                .collect();
            holes.sort_by(|a, b| a.points.cmp(&b.points));
            if holes != expected.holes {
                return Err(error(
                    "hole_ownership",
                    "Holes must belong to their immediate containing outer ring.",
                ));
            }
        }
        Ok(())
    }
    pub fn boolean(
        &self,
        other: &Self,
        op: BooleanOp,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<PolygonOperation> {
        budget.temporary(|budget| {
            let output = self.boolean_inner(other, op, policy, budget)?;
            let retained = output.retained_bytes()?;
            Ok((output, retained))
        })
    }
    fn boolean_inner(
        &self,
        other: &Self,
        op: BooleanOp,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<PolygonOperation> {
        self.validate(policy, budget)?;
        other.validate(policy, budget)?;
        let paths = budget.temporary(|budget| {
            reserve_backend(self.rings().chain(other.rings()), 0, 1, budget)?;
            let (a, b) = (self.paths(), other.paths());
            use clipper2_rust::FillRule;
            let kind = match op {
                BooleanOp::Union => clipper2_rust::ClipType::Union,
                BooleanOp::Intersection => clipper2_rust::ClipType::Intersection,
                BooleanOp::Difference => clipper2_rust::ClipType::Difference,
            };
            let paths = execute_backend(budget, |meter| {
                clipper2_rust::boolean_op_64_budgeted(kind, FillRule::NonZero, &a, &b, meter)
            })?;
            let retained = paths_capacity_bytes(&paths)?;
            Ok((paths, retained))
        })?;
        self.finish(
            paths,
            self.boundary_error_bound_mm
                .max(other.boundary_error_bound_mm),
            policy,
            budget,
        )
    }
    pub fn offset(
        &self,
        delta_mm: f64,
        join: OffsetJoin,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<PolygonOperation> {
        budget.temporary(|budget| {
            let output = self.offset_inner(delta_mm, join, policy, budget)?;
            let retained = output.retained_bytes()?;
            Ok((output, retained))
        })
    }
    fn offset_inner(
        &self,
        delta_mm: f64,
        join: OffsetJoin,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<PolygonOperation> {
        self.validate(policy, budget)?;
        let q = Quantizer::new(policy)?;
        let delta = q.tick(delta_mm)?;
        if (q.mm(delta) - delta_mm).abs() > policy.max_boundary_error_mm {
            return Err(error(
                "numeric_policy",
                "Offset quantization exceeds error allowance.",
            ));
        }
        let (jt, miter) = match join {
            OffsetJoin::Miter { limit } if limit.is_finite() && (2.0..=100.0).contains(&limit) => {
                (clipper2_rust::JoinType::Miter, limit)
            }
            OffsetJoin::Square => (clipper2_rust::JoinType::Square, 2.),
            _ => {
                return Err(error(
                    "offset_policy",
                    "Miter limit must be finite and in [2,100].",
                ));
            }
        };
        let expansion = (delta.unsigned_abs() as f64 * miter).ceil();
        for p in self.rings().flat_map(|r| &r.points) {
            if p.x.unsigned_abs() as f64 + expansion > policy.max_coordinate_ticks as f64
                || p.y.unsigned_abs() as f64 + expansion > policy.max_coordinate_ticks as f64
            {
                return Err(error(
                    "coordinate_range",
                    "Offset envelope exceeds declared working range.",
                ));
            }
        }
        // Only Polygon + Miter/Square are exposed here. ClipperOffset::offset_point
        // emits at most three points per vertex (a concave join), two for square,
        // or one for miter. Build that linear raw output first, then reserve
        // cleanup from its actual edges. Every join is within
        // max(2, miter_limit) * |delta| of its vertex, before integer rounding.
        // Coordinate-range validation above also bounds this conversion.
        let raw = budget.temporary(|budget| {
            reserve_offset_generation(self, budget)?;
            let raw = execute_backend(budget, |meter| {
                clipper2_rust::generate_raw_offset_budgeted(
                    &self.paths(),
                    delta as f64,
                    jt,
                    miter,
                    0.,
                    meter,
                )
            })?;
            let retained = paths_capacity_bytes(&raw.paths)?;
            Ok((raw, retained))
        })?;
        let paths = if raw.cleanup.is_none() {
            // Exact zero-delta copy semantics; moving the already charged
            // vectors allocates no new storage and requires no cleanup union.
            raw.paths
        } else {
            budget.temporary(|budget| {
                // Raw offset construction can contain collapsed paths. Their
                // disappearance is decided by the pinned cleanup and reported
                // below, not mistaken for an accepted input contour.
                Self::reserve_actual_paths(&raw.paths, policy, budget, false).map_err(
                    |mut failure| {
                        failure.message = format!(
                            "Polygon-offset cleanup ({} raw paths): {}",
                            raw.paths.len(),
                            failure.message
                        );
                        failure
                    },
                )?;
                let paths = execute_backend(budget, |meter| {
                    clipper2_rust::finish_raw_offset_budgeted(raw, meter)
                })?;
                let retained = paths_capacity_bytes(&paths)?;
                Ok((paths, retained))
            })?
        };
        self.finish(
            paths,
            self.boundary_error_bound_mm * miter + (q.mm(delta) - delta_mm).abs() * miter,
            policy,
            budget,
        )
    }
    fn finish(
        &self,
        paths: clipper2_rust::Paths64,
        inherited_error_mm: f64,
        policy: &AccuracyPolicy,
        budget: &mut WorkBudget,
    ) -> Result<PolygonOperation> {
        budget.checkpoint()?;
        let propagated = inherited_error_mm + policy.quantum_mm * 2.;
        if !propagated.is_finite() || propagated > policy.max_boundary_error_mm {
            return Err(error(
                "numeric_uncertainty",
                "Boolean/offset construction bound exceeds the requested boundary error allowance.",
            ));
        }
        let rings: Vec<Ring> = paths
            .into_iter()
            .map(|p| Ring {
                points: p.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
            })
            .collect();
        let (polygons, generated_topology) =
            normalize_generated_rings_tolerant(rings, policy, propagated, budget)?;
        let propagated = polygons.boundary_error_bound_mm;
        let mut vanished = Vec::new();
        let mut split = Vec::new();
        let mut filled_holes = Vec::new();
        let diagnostic_bounds = diagnostic_output_bounds(&polygons, budget)?;
        for (i, region) in self.regions.iter().enumerate() {
            let (empty, occupied) = budget.temporary(|budget| {
                let clips = diagnostic_clip_rings(&diagnostic_bounds, &region.outer, budget)?;
                reserve_backend(
                    std::iter::once(&region.outer)
                        .chain(region.holes.iter())
                        .chain(clips.iter().copied()),
                    0,
                    1,
                    budget,
                )?;
                let original = diagnostic_paths(
                    std::iter::once(&region.outer).chain(region.holes.iter()),
                    budget,
                )?;
                let clips = diagnostic_paths(clips.into_iter(), budget)?;
                let common = execute_backend(budget, |meter| {
                    clipper2_rust::boolean_op_64_budgeted(
                        clipper2_rust::ClipType::Intersection,
                        clipper2_rust::FillRule::NonZero,
                        &original,
                        &clips,
                        meter,
                    )
                })?;
                let mut occupied = 0;
                for path in &common {
                    let points = path
                        .iter()
                        .map(|p| Point { x: p.x, y: p.y })
                        .collect::<Vec<_>>();
                    if area2(&points)? > 0 {
                        occupied += 1;
                    }
                }
                Ok(((common.is_empty(), occupied), 0))
            })?;
            if empty {
                budget.charge(32, 1)?;
                vanished.push(i);
            }
            if occupied > 1 {
                budget.charge(32, 1)?;
                split.push(i);
            }
            for (hole_index, hole) in region.holes.iter().enumerate() {
                let empty = budget.temporary(|budget| {
                    let clips = diagnostic_clip_rings(&diagnostic_bounds, hole, budget)?;
                    reserve_backend(
                        std::iter::once(hole).chain(clips.iter().copied()),
                        0,
                        1,
                        budget,
                    )?;
                    let mut void = diagnostic_paths(std::iter::once(hole), budget)?;
                    budget.charge(0, hole.points.len() as u64)?;
                    void[0].reverse();
                    let clips = diagnostic_paths(clips.into_iter(), budget)?;
                    // Even no selected clips must pass through cleanup: the
                    // pinned backend may discard a tiny subject triangle.
                    let remaining = execute_backend(budget, |meter| {
                        clipper2_rust::boolean_op_64_budgeted(
                            clipper2_rust::ClipType::Difference,
                            clipper2_rust::FillRule::NonZero,
                            &void,
                            &clips,
                            meter,
                        )
                    })?;
                    Ok((remaining.is_empty(), 0))
                })?;
                if empty {
                    budget.charge(64, 1)?;
                    filled_holes.push((i, hole_index));
                }
            }
        }
        drop(diagnostic_bounds);
        // Compiled identity has seven planar source hashes, the vendor aggregate
        // and two build hashes. Reserve its small owned strings/tree before
        // construction; retain that allowance with the result so an enclosing
        // temporary scope cannot refund it.
        budget.charge(8192, 1)?;
        Ok(PolygonOperation {
            implementation: super::implementation_identity(),
            input_components: self.regions.len(),
            output_components: polygons.regions.len(),
            input_holes: self.regions.iter().map(|r| r.holes.len()).sum(),
            output_holes: polygons.regions.iter().map(|r| r.holes.len()).sum(),
            vanished_input_components: vanished,
            split_input_components: split,
            filled_input_holes: filled_holes,
            polygons,
            boundary_error_bound_mm: propagated,
            generated_topology,
            attribution: "input-set ancestry only; generated Boolean/offset edges need explicit source-feature transfer",
        })
    }
}
/// Crate entry point for GENERATED Boolean/offset/sweep output (exported as
/// `planar::normalize_generated_rings`): strict normalization first; a
/// tolerable refusal (`tolerable_generated_refusal`) is resolved by
/// `tolerant_generated_assembly`, whose repairs are recorded in the returned
/// topology. Source contours never enter here.
pub(crate) fn normalize_generated_rings_tolerant(
    rings: Vec<Ring>,
    policy: &AccuracyPolicy,
    inherited_error_mm: f64,
    budget: &mut WorkBudget,
) -> Result<(PolygonSet, super::GeneratedTopology)> {
    match super::generated::normalize_generated_rings(
        rings.clone(),
        policy,
        inherited_error_mm,
        budget,
    ) {
        Ok(result) => Ok(result),
        Err(refusal) if tolerable_generated_refusal(&refusal.code) => {
            tolerant_generated_assembly(rings, policy, inherited_error_mm, refusal, budget)
        }
        Err(e) => Err(e),
    }
}
/// Sliver threshold of tolerant generated assembly: area below
/// `k * (0.012 mm)^2` with k = 1 (the donors' 0.012 mm resolution), as doubled
/// area in ticks^2 of the policy quantum.
pub(crate) fn sliver_area2_threshold(policy: &AccuracyPolicy) -> i128 {
    let side = super::DONOR_RESOLUTION_MM / policy.quantum_mm;
    (2. * side * side) as i128
}
/// Strict refusals of generated output that a NonZero recomposition (and
/// the bounded repairs after it) can resolve: contacts the strict
/// representation cannot hold, orientation noise, and self-crossing walks
/// (e.g. a rounded figure-eight whose lobes cancel in signed area).
fn tolerable_generated_refusal(code: &str) -> bool {
    matches!(
        code,
        "touching_contours" | "contour_orientation" | "self_intersecting_contour"
    )
}
/// Tolerant assembly of GENERATED Boolean/offset output (never source
/// contours), entered only after strict normalization refused it with touching
/// contours, contour orientation or a self-crossing walk
/// (`tolerable_generated_refusal`). First the output walks are recomposed by a
/// NonZero union (the filled domain is unchanged; island/hole contacts that the
/// strict representation cannot hold are merged by the fill rule). If strict
/// normalization still refuses, the recomposed walks are split at exact
/// repeated vertices, generated rings below the sliver threshold
/// (`sliver_area2_threshold`) are dropped - each located by its walk, its exact
/// area and its displacement bound sqrt(area / pi) - and every vertex a hole
/// shares with its containing ring is separated by at most
/// `PINCH_SEARCH_TICKS` (`separate_hole_container_contacts`); the largest
/// displacement is folded into the error bound and the remainder is
/// normalized again. Anything still refused returns the original refusal with
/// what was tried.
fn tolerant_generated_assembly(
    rings: Vec<Ring>,
    policy: &AccuracyPolicy,
    inherited_error_mm: f64,
    refusal: super::PlanarError,
    budget: &mut WorkBudget,
) -> Result<(PolygonSet, super::GeneratedTopology)> {
    let to_paths = |rings: &[Ring]| -> clipper2_rust::Paths64 {
        rings
            .iter()
            .map(|r| {
                r.points
                    .iter()
                    .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                    .collect()
            })
            .collect()
    };
    let from_paths = |paths: clipper2_rust::Paths64| -> Vec<Ring> {
        paths
            .into_iter()
            .map(|p| Ring {
                points: p.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
            })
            .collect()
    };
    let noted = |failure: &super::PlanarError| format!("{}: {}", failure.code, failure.message);
    // 1. NonZero recomposition: two quanta for the pinned union's rounding.
    let recomposed_error = inherited_error_mm + 2. * policy.quantum_mm;
    let composed = from_paths(PolygonSet::union_generated_paths(
        &to_paths(&rings),
        policy,
        budget,
    )?);
    let second = if recomposed_error <= policy.max_boundary_error_mm {
        super::generated::normalize_generated_rings(composed.clone(), policy, recomposed_error, budget)
    } else {
        Err(error(
            "numeric_uncertainty",
            "Fill-rule recomposition exceeds the boundary error allowance.",
        ))
    };
    let failure = match second {
        Ok((polygons, mut topology)) => {
            profile_tolerant(&refusal, "recomposition", 0, 0);
            topology.recomposed_walks.insert(0, rings);
            topology.added_error_bound_mm = polygons.boundary_error_bound_mm - inherited_error_mm;
            return Ok((polygons, topology));
        }
        Err(e) if tolerable_generated_refusal(&e.code) => e,
        Err(e) => {
            return Err(error(
                &refusal.code,
                format!(
                    "{} Tolerant assembly: NonZero recomposition failed ({}).",
                    refusal.message,
                    noted(&e)
                ),
            ));
        }
    };
    // 2. Split the recomposed walks at exact repeated vertices (a pinch in one
    // walk becomes an outer and a hole sharing that vertex; no coordinate
    // moves), then drop generated slivers and separate hole/container vertex
    // contacts. Both repairs are recorded in the ring-correction entry (walk,
    // exact signed areas, displacement and filled-area change) so every
    // existing consumer of the topology report sees that the output differs
    // from the backend walks.
    let (split, _) = super::generated::split_generated_walks(composed, budget)?;
    let threshold = sliver_area2_threshold(policy);
    let mut kept = Vec::with_capacity(split.len());
    let mut corrections = Vec::new();
    let mut displacement = 0f64;
    for ring in split {
        let signed = area2(&ring.points)?;
        if signed.abs() < threshold {
            let area_mm2 = signed.unsigned_abs() as f64 * policy.quantum_mm.powi(2) / 2.;
            let bound = (area_mm2 / std::f64::consts::PI).sqrt().next_up();
            displacement = displacement.max(bound);
            budget.charge(
                (ring.points.len() * std::mem::size_of::<Point>() + 256) as u64,
                ring.points.len() as u64,
            )?;
            corrections.push(super::GeneratedOrientationCorrection {
                original: ring,
                original_signed_area2_ticks: signed.to_string(),
                normalized_signed_area2_ticks: "0".into(),
                boundary_displacement_mm: bound,
                nonzero_filled_area_change_mm2: if signed > 0 { -area_mm2 } else { area_mm2 },
                domain_equivalence: "sliver_dropped: generated ring below k=1 x (0.012 mm)^2 removed after strict touching_contours/contour_orientation refusal and NonZero recomposition; not domain-equivalent; every point whose fill changed lies within the displacement bound sqrt(area/pi) of unchanged material of its new state",
            });
        } else {
            kept.push(ring);
        }
    }
    let dropped = corrections.len();
    let separated = separate_hole_container_contacts(&mut kept, policy, budget)?;
    for correction in &separated {
        displacement = displacement.max(correction.boundary_displacement_mm);
    }
    let pinches = separated.len();
    corrections.extend(separated);
    let repaired_error = (recomposed_error + displacement).next_up();
    if corrections.is_empty() || repaired_error > policy.max_boundary_error_mm {
        return Err(error(
            &refusal.code,
            format!(
                "{} Tolerant assembly: NonZero recomposition still refused ({}); {} generated ring(s) below the sliver threshold of {} ticks^2 doubled area (k = 1 x (0.012 mm)^2) and {} hole/container vertex contact(s){}.",
                refusal.message,
                noted(&failure),
                dropped,
                threshold,
                pinches,
                if corrections.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", whose displacement bound {displacement:.6} mm would exceed the {} mm allowance",
                        policy.max_boundary_error_mm
                    )
                }
            ),
        ));
    }
    match super::generated::normalize_generated_rings(kept, policy, repaired_error, budget) {
        Ok((polygons, mut topology)) => {
            profile_tolerant(&refusal, "sliver_and_pinch_repair", dropped, pinches);
            topology.recomposed_walks.insert(0, rings);
            corrections.extend(std::mem::take(&mut topology.orientation_corrections));
            topology.orientation_corrections = corrections;
            topology.added_error_bound_mm = polygons.boundary_error_bound_mm - inherited_error_mm;
            Ok((polygons, topology))
        }
        Err(e) => Err(error(
            &refusal.code,
            format!(
                "{} Tolerant assembly: after NonZero recomposition ({}), dropping {} sliver ring(s) and separating {} hole/container vertex contact(s), still refused ({}).",
                refusal.message,
                noted(&failure),
                dropped,
                pinches,
                noted(&e)
            ),
        )),
    }
}

/// Opt-in (FSLICER_PROFILE_MESH) count of tolerant generated assemblies;
/// the retained record is the operation's topology report.
fn profile_tolerant(refusal: &super::PlanarError, step: &str, slivers: usize, pinches: usize) {
    if std::env::var_os("FSLICER_PROFILE_MESH").is_some() {
        eprintln!(
            "fslicer_tolerant_assembly {}",
            serde_json::json!({"refusal": refusal.code, "step": step, "slivers_dropped": slivers, "pinches_separated": pinches})
        );
    }
}
/// Largest Chebyshev radius, in ticks, searched for a separating vertex.
const PINCH_SEARCH_TICKS: i64 = 4;

/// Separate every vertex a generated hole shares with a larger CCW ring (its
/// container or an ancestor): the strict representation admits sibling-hole
/// and island/containing-hole vertex contacts but never a hole touching its
/// containing outer, which a NonZero union legitimately produces at a pinch.
/// The hole's copy of the vertex moves to the nearest lattice point (Chebyshev
/// radius <= PINCH_SEARCH_TICKS, ordered by squared distance then x, y) that
/// lies strictly inside the hole's own wedge at that vertex, so the hole
/// shrinks by two thin triangles and a bridge of material at most one
/// displacement wide joins the two sides of the pinch. Every moved vertex is
/// recorded with the original hole walk; strict validation follows.
fn separate_hole_container_contacts(
    rings: &mut [Ring],
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<Vec<super::GeneratedOrientationCorrection>> {
    let areas = rings
        .iter()
        .map(|r| area2(&r.points))
        .collect::<Result<Vec<_>>>()?;
    node_hole_container_contacts(rings, &areas, budget)?;
    let count = rings.iter().map(|r| r.points.len()).sum::<usize>();
    budget.charge((count * 32) as u64, count as u64)?;
    let mut at: Vec<(Point, usize, usize)> = rings
        .iter()
        .enumerate()
        .flat_map(|(r, ring)| ring.points.iter().enumerate().map(move |(v, p)| (*p, r, v)))
        .collect();
    at.sort_unstable();
    let mut moves: Vec<(usize, usize)> = Vec::new();
    for group in at.chunk_by(|a, b| a.0 == b.0) {
        if group.len() < 2 {
            continue;
        }
        for &(_, h, v) in group {
            if areas[h] < 0
                && group
                    .iter()
                    .any(|&(_, o, _)| o != h && areas[o] > 0 && areas[o] > -areas[h])
            {
                moves.push((h, v));
            }
        }
    }
    drop(at);
    moves.sort_unstable();
    moves.dedup();
    let mut originals: Vec<(usize, Ring)> = Vec::new();
    let mut displacement_ticks: Vec<(usize, f64)> = Vec::new();
    for &(h, v) in &moves {
        let ring = &rings[h];
        let n = ring.points.len();
        let (a, c, b) = (
            ring.points[(v + n - 1) % n],
            ring.points[v],
            ring.points[(v + 1) % n],
        );
        let Some(moved) = wedge_interior_point(a, c, b, areas[h].signum()) else {
            return Err(error(
                "touching_contours",
                format!(
                    "Hole/container vertex contact at {c:?} has no lattice point within {PINCH_SEARCH_TICKS} ticks strictly inside the hole wedge {a:?}->{c:?}->{b:?}."
                ),
            ));
        };
        if originals.last().is_none_or(|(r, _)| *r != h) {
            budget.charge(
                (ring.points.len() * std::mem::size_of::<Point>() + 256) as u64,
                ring.points.len() as u64,
            )?;
            originals.push((h, ring.clone()));
            displacement_ticks.push((h, 0.));
        }
        let d = ((moved.x - c.x) as f64).hypot((moved.y - c.y) as f64);
        let slot = displacement_ticks.last_mut().expect("pushed above");
        slot.1 = slot.1.max(d);
        rings[h].points[v] = moved;
    }
    originals
        .into_iter()
        .zip(displacement_ticks)
        .map(|((h, original), (_, d))| {
            let before = areas[h];
            let after = area2(&rings[h].points)?;
            Ok(super::GeneratedOrientationCorrection {
                original,
                original_signed_area2_ticks: before.to_string(),
                normalized_signed_area2_ticks: after.to_string(),
                boundary_displacement_mm: (d * policy.quantum_mm).next_up(),
                nonzero_filled_area_change_mm2: (after - before) as f64 * policy.quantum_mm.powi(2)
                    / 2.,
                domain_equivalence: "pinch_separated: vertex a generated hole shared with its containing CCW ring moved strictly into the hole's own wedge after strict touching_contours refusal and NonZero recomposition; not domain-equivalent; every changed point lies within the displacement of the original hole edges",
            })
        })
        .collect()
}

/// A generated hole can touch its container with a vertex lying inside one
/// of the container's edges (or the reverse) rather than at a shared vertex;
/// the NonZero union does not node such T contacts. Insert every such vertex
/// into the edge that contains it exactly (no coordinate moves; the edge's
/// point set is unchanged), so `separate_hole_container_contacts` sees a
/// shared vertex. Only hole / larger-CCW-ring pairs are noded.
fn node_hole_container_contacts(
    rings: &mut [Ring],
    areas: &[i128],
    budget: &mut WorkBudget,
) -> Result<usize> {
    let qualifies = |i: usize, j: usize| {
        (areas[i] < 0 && areas[j] > 0 && areas[j] > -areas[i])
            || (areas[j] < 0 && areas[i] > 0 && areas[i] > -areas[j])
    };
    let ring_index = RingCandidateIndex::new(rings, budget)?;
    let max_edges = rings.iter().map(|r| r.points.len()).max().unwrap_or(0);
    budget.charge((2 * max_edges * std::mem::size_of::<usize>()) as u64, 0)?;
    let mut ring_candidates = Vec::with_capacity(rings.len());
    let mut edges = Vec::with_capacity(max_edges);
    let mut indexes: Vec<Option<ValidationEdgeIndex>> = (0..rings.len()).map(|_| None).collect();
    // (ring, edge, squared distance from the edge start, point)
    let mut insertions: Vec<(usize, usize, i128, Point)> = Vec::new();
    for i in 0..rings.len() {
        ring_index.query(i, &mut ring_candidates, budget)?;
        for &j in &ring_candidates {
            if i == j || !qualifies(i, j) {
                continue;
            }
            if indexes[j].is_none() {
                indexes[j] = Some(ValidationEdgeIndex::new(&rings[j], budget)?);
            }
            let index = indexes[j].as_ref().expect("built above");
            let n = rings[j].points.len();
            let near = ring_index.0.boxes[j];
            for &v in &rings[i].points {
                let point = RingBounds { min: v, max: v };
                if near.disjoint(&point) {
                    continue;
                }
                index.query(point, &mut edges, budget)?;
                for &b in &edges {
                    let (r, t) = (rings[j].points[b], rings[j].points[(b + 1) % n]);
                    if v != r && v != t && on_segment(v, r, t) {
                        let d = i128::from(v.x - r.x).pow(2) + i128::from(v.y - r.y).pow(2);
                        budget.charge(64, 1)?;
                        insertions.push((j, b, d, v));
                    }
                }
            }
        }
    }
    drop(indexes);
    insertions.sort_unstable();
    insertions.dedup();
    let inserted = insertions.len();
    for group in insertions.chunk_by(|x, y| x.0 == y.0) {
        let j = group[0].0;
        let old = std::mem::take(&mut rings[j].points);
        let mut points = Vec::with_capacity(old.len() + group.len());
        let mut next = group.iter().peekable();
        for (b, p) in old.into_iter().enumerate() {
            points.push(p);
            while let Some(&&(_, edge, _, v)) = next.peek() {
                if edge != b {
                    break;
                }
                points.push(v);
                next.next();
            }
        }
        rings[j].points = points;
    }
    Ok(inserted)
}

/// Nearest lattice point to `c` (Chebyshev radius 1..=PINCH_SEARCH_TICKS,
/// by squared distance then coordinates) strictly inside the wedge of the ring
/// region at vertex `c` between edges a->c and c->b. `sign` is the ring's
/// orientation: its region lies left of its edges when +1, right when -1.
fn wedge_interior_point(a: Point, c: Point, b: Point, sign: i128) -> Option<Point> {
    let side = |p: Point, q: Point, x: Point| sign * orient(p, q, x) > 0;
    let turn = sign * orient(a, c, b);
    let inside = |x: Point| {
        if turn > 0 {
            side(a, c, x) && side(c, b, x)
        } else if turn < 0 {
            side(a, c, x) || side(c, b, x)
        } else {
            // Straight through c: one half-plane. A reversal has no interior.
            let forward =
                (c.x - a.x) as i128 * (b.x - c.x) as i128 + (c.y - a.y) as i128 * (b.y - c.y) as i128;
            forward > 0 && side(a, c, x)
        }
    };
    for radius in 1..=PINCH_SEARCH_TICKS {
        let mut ring: Vec<(i64, i64, i64)> = Vec::new();
        for dx in -radius..=radius {
            for dy in -radius..=radius {
                if dx.abs().max(dy.abs()) == radius {
                    ring.push((dx * dx + dy * dy, dx, dy));
                }
            }
        }
        ring.sort_unstable();
        for (_, dx, dy) in ring {
            let x = Point {
                x: c.x + dx,
                y: c.y + dy,
            };
            if x != a && x != b && inside(x) {
                return Some(x);
            }
        }
    }
    None
}

impl PolygonOperation {
    fn retained_bytes(&self) -> Result<u64> {
        let mut bytes = self
            .polygons
            .retained_bytes()?
            .checked_add(self.generated_topology.retained_bytes()?)
            .ok_or_else(allocation_overflow)?
            .checked_add(8192)
            .ok_or_else(allocation_overflow)?;
        for (capacity, width) in [
            (
                self.vanished_input_components.capacity(),
                std::mem::size_of::<usize>(),
            ),
            (
                self.split_input_components.capacity(),
                std::mem::size_of::<usize>(),
            ),
            (
                self.filled_input_holes.capacity(),
                std::mem::size_of::<(usize, usize)>(),
            ),
        ] {
            bytes = bytes
                .checked_add(
                    (capacity as u64)
                        .checked_mul(width as u64)
                        .ok_or_else(allocation_overflow)?,
                )
                .ok_or_else(allocation_overflow)?;
        }
        Ok(bytes)
    }
}
#[derive(Clone, Copy, Debug)]
struct EdgeEnvelope {
    min_x: i64,
    max_x: i64,
    min_y: i64,
    max_y: i64,
}

#[derive(Clone, Copy)]
struct EdgeCandidate {
    bounds: EdgeEnvelope,
    /// Present only for actual generated/input edges. Offset groups enclose up
    /// to three not-yet-generated edges and must retain their box-only bound.
    segment: Option<[Point; 2]>,
    /// Unique input-vertex identities, not coordinate equivalence. These only
    /// identify structural adjacency within one actual closed input path.
    vertices: Option<[usize; 2]>,
}

fn profile_rings(start: Option<&std::time::Instant>, stage: &str, rings: usize, points: u64) {
    if let Some(start) = start {
        eprintln!(
            "fslicer_polygon_profile {}",
            serde_json::json!({"stage":stage,"rings":rings,"points":points,"elapsed_s":start.elapsed().as_secs_f64()})
        );
    }
}

fn allocation_overflow() -> super::PlanarError {
    error("resource_budget", "Polygon reservation overflow.")
}

fn execute_backend<T>(
    budget: &mut WorkBudget,
    operation: impl FnOnce(
        &clipper2_rust::ExecutionMeter,
    ) -> std::result::Result<T, clipper2_rust::ExecutionError>,
) -> Result<T> {
    // Shared meter allocation and thread-local clone fit this fixed allowance;
    // the surrounding temporary scope releases them after the call.
    budget.charge(256, 0)?;
    let (work, deadline, cancelled) = budget.backend_allowance();
    let meter = clipper2_rust::ExecutionMeter::new(work, deadline, cancelled);
    let output = operation(&meter);
    // This debit happens even when the backend returned no usable geometry.
    budget.settle_backend_work(meter.consumed_work())?;
    output.map_err(|failure| {
        use clipper2_rust::ExecutionError;
        let code = match failure {
            ExecutionError::WorkLimit | ExecutionError::Deadline => "resource_budget",
            ExecutionError::Cancelled => "cancelled",
            ExecutionError::EngineFailure | ExecutionError::NestedExecution => "polygon_backend",
        };
        error(code, failure.to_string())
    })
}

/// Actual allocated capacities, not point counts: oversized returned vectors
/// remain charged even when the backend retained spare slots during construction.
fn paths_capacity_bytes(paths: &clipper2_rust::Paths64) -> Result<u64> {
    let base = (paths.capacity() as u64)
        .checked_mul(std::mem::size_of::<clipper2_rust::Path64>() as u64)
        .ok_or_else(allocation_overflow)?;
    paths.iter().try_fold(base, |sum, path| {
        (path.capacity() as u64)
            .checked_mul(std::mem::size_of::<clipper2_rust::Point64>() as u64)
            .and_then(|bytes| sum.checked_add(bytes))
            .ok_or_else(allocation_overflow)
    })
}

/// Requested resident bytes and the largest exclusive moving-reallocation or
/// stable-sort allocation for a Vec created empty and changed only by push/clear.
/// This helper is deliberately NOT used for reserve/with_capacity or aggregate
/// nested output buffers. The pinned engine's arena call sites are audited below.
fn push_arena_bytes<T>(maximum_len: u64, stable_sort: bool) -> Result<(u64, u64)> {
    let width = std::mem::size_of::<T>() as u64;
    if width == 0 || maximum_len == 0 {
        return Ok((0, 0));
    }
    // Rust 1.98.0 RawVec::grow_amortized with push requests len+1. Empty
    // arenas therefore visit exactly min, 2*min, 4*min, ... capacities.
    let minimum = if width == 1 {
        8
    } else if width <= 1024 {
        4
    } else {
        1
    };
    let slots = maximum_len
        .max(minimum)
        .checked_next_power_of_two()
        .ok_or_else(allocation_overflow)?;
    let resident = slots.checked_mul(width).ok_or_else(allocation_overflow)?;
    let old_slots = if slots == minimum { 0 } else { slots / 2 };
    // Only LocalMinima, IntersectNode and HorzSegment are sorted. Their 48-item
    // minimum scratch fits std's 4096-byte stack buffer; any heap request is
    // <= sorted len. Refuse a changed layout rather than assuming that remains so.
    if stable_sort && width.checked_mul(48).ok_or_else(allocation_overflow)? > 4096 {
        return Err(error(
            "polygon_backend",
            "Sorted arena layout exceeds the audited stack-scratch bound.",
        ));
    }
    let transient_slots = old_slots.max(if stable_sort { maximum_len } else { 0 });
    Ok((
        resident,
        transient_slots
            .checked_mul(width)
            .ok_or_else(allocation_overflow)?,
    ))
}

/// Memory bound for the pinned clipper2-rust 1.1.0 closed Paths64 engine.
/// `n` bounds raw input edges; `k` bounds unordered pairs of edges which can
/// meet beyond their ordinary structural input join, including collinear
/// overlap, cross-path endpoint contact and construction rounding.
/// This is an allocation allowance, not a prediction of RSS or geometric output.
fn backend_bytes(n: u64, k: u64) -> Result<u64> {
    use clipper2_rust::engine::{
        Active, ClipperBase, HorzJoin, HorzSegment, IntersectNode, LocalMinima, OutPt, OutRec,
        Vertex,
    };
    use std::mem::size_of;

    // Count bounds are unchanged: one incidence per original endpoint and two
    // per candidate contact. Allow eight OutPts (including discarded cleanup
    // nodes), four OutRecs and two trial horizontal records per incidence;
    // one IntersectNode and HorzJoin per contact. No open or PolyTree route is
    // admitted here: its recursive OutRec.path/splits buffers need another bound.
    let incidences = n
        .checked_add(k.checked_mul(2).ok_or_else(allocation_overflow)?)
        .ok_or_else(allocation_overflow)?;
    let points = incidences.checked_mul(8).ok_or_else(allocation_overflow)?;
    let records = incidences.checked_mul(4).ok_or_else(allocation_overflow)?;
    let horizontals = incidences.checked_mul(2).ok_or_else(allocation_overflow)?;
    let twice_n = n.checked_mul(2).ok_or_else(allocation_overflow)?;

    // engine.rs::{new,clear,clean_up,add_path,new_active,new_out_rec,
    // new_out_pt,add_loc_min,insert_scanline,add_new_intersect_node,
    // convert_horz_segs_to_joins}: these nine arenas start empty and are grown
    // solely by push. clear retains the maximum earlier capacity. BinaryHeap's
    // underlying Vec has the same push growth. No reserve, shrink or cloning
    // changes any of these arena capacities. Vertex-index/output buffers do
    // use different allocation patterns and are accounted separately below.
    let arenas = [
        push_arena_bytes::<Vertex>(n, false)?,
        push_arena_bytes::<Active>(twice_n, false)?,
        push_arena_bytes::<LocalMinima>(n, true)?,
        push_arena_bytes::<i64>(twice_n, false)?,
        push_arena_bytes::<OutPt>(points, false)?,
        push_arena_bytes::<OutRec>(records, false)?,
        push_arena_bytes::<HorzSegment>(horizontals, true)?,
        push_arena_bytes::<IntersectNode>(k, true)?,
        push_arena_bytes::<HorzJoin>(k, false)?,
    ];

    // Audited std: Rust 1.98.0, 88d9e12ae178fab0fb5cc050a94da85685d449ea,
    // alloc/raw_vec/mod.rs::{try_allocate_in,grow_amortized}, alloc/slice.rs
    // BufGuard<Vec<T>>, core/slice/sort/stable::{mod,drift}.rs. Comparators do
    // not allocate, and the backend is synchronous. At most ONE moving old
    // buffer or sort scratch is live, even while all resident arenas remain.
    // This bounds requested heap storage, not allocator metadata or stack/RSS.
    let mut resident = 0u64;
    let mut transient = 0u64;
    for (capacity, extra) in arenas {
        resident = resident
            .checked_add(capacity)
            .ok_or_else(allocation_overflow)?;
        transient = transient.max(extra);
    }

    let point = size_of::<clipper2_rust::Point64>() as u64;
    let path = size_of::<clipper2_rust::Path64>() as u64;
    let index = size_of::<usize>() as u64;
    let input_count = n.checked_add(4).ok_or_else(allocation_overflow)?;
    let output_count = incidences.checked_add(4).ok_or_else(allocation_overflow)?;

    // Live non-arena storage:
    // * one materialized caller Paths64, one temporary add_path point clone;
    // * vertex_lists headers and exact TrustedLen vertex-index buffers;
    // * all output point buffers plus the output Paths64 headers. build_paths64
    //   reserves headers at the current OutRec count, which cleanup may increase.
    // Caller raw paths already charged by generated/offset APIs remain charged;
    // including one input copy here also covers boolean()/finish() conversions
    // from Ring that are allocated only after this reservation.
    //
    // Miter/Square/Joined Group clones, per-path offset clones, normals and raw
    // construction arrays do NOT coexist as uncharged buffers in this engine.
    // reserve_offset_generation / joined_round_generation_bytes own their earlier
    // phase; only the exactly charged raw output escapes into cleanup. Both
    // finish_raw_offset_budgeted (shared by all staged offsets/strokes) and the
    // Boolean API construct fresh Clipper64 engines, never ClipperOffset.
    //
    // Keep the general 2*(N+4) capacity bound for these reserve/clone/nested
    // families. For nested output points, sum len <= eight/incidence; retained
    // paths have >=2 points, so min-four capacity fits twice each retained len.
    // Only one unfinished path exists; the padding covers its startup. Moving
    // header vectors never clones any separately charged point/index buffer.
    let input_storage = input_count
        .checked_mul(index + 2 * point + 2 * path)
        .ok_or_else(allocation_overflow)?;
    let output_storage = output_count
        .checked_mul(8 * point + 4 * path)
        .ok_or_else(allocation_overflow)?;
    resident = resident
        .checked_add(
            input_storage
                .checked_add(output_storage)
                .and_then(|bytes| bytes.checked_mul(2))
                .ok_or_else(allocation_overflow)?,
        )
        .ok_or_else(allocation_overflow)?;
    // Each candidate is ONE growing buffer; two input point/header families
    // never grow together. One output path can hold all output points, so its
    // aggregate point bound remains eligible for this maximum.
    for extra in [
        input_count.checked_mul(index),
        input_count.checked_mul(point),
        input_count.checked_mul(path),
        output_count.checked_mul(8 * point),
        output_count.checked_mul(4 * path),
    ] {
        transient = transient.max(extra.ok_or_else(allocation_overflow)?);
    }
    resident
        .checked_add(transient)
        .and_then(|bytes| bytes.checked_add(size_of::<ClipperBase>() as u64))
        .ok_or_else(allocation_overflow)
}

/// Reserve memory before constructing paths or entering the metered backend.
/// Offset edge groups have at most `copies` edges in each source-edge envelope:
/// at most two within the start vertex's join and one connecting to the next
/// vertex's join. For Boolean calls copies=1, expansion=0. For nonzero closed
/// miter/square offsets copies=3 and expansion=ceil(|delta|*max(2,miter_limit)).
/// Thus k <= copies² * overlapping envelope pairs + n_source*C(copies,2).
/// Expanded boxes deliberately overcount; no predicate or source point changes.
fn reserve_backend<'a>(
    rings: impl Iterator<Item = &'a Ring>,
    expansion: i64,
    copies: u64,
    budget: &mut WorkBudget,
) -> Result<()> {
    use std::mem::size_of;
    let mut inputs = Vec::new();
    let mut count = 0usize;
    for ring in rings {
        count = count
            .checked_add(ring.points.len())
            .ok_or_else(allocation_overflow)?;
        budget.charge(4 * size_of::<&Ring>() as u64, 1)?;
        inputs.try_reserve(1).map_err(|_| allocation_overflow())?;
        inputs.push(ring);
    }
    let mut vertex_base = 0;
    reserve_edges(
        count,
        inputs.iter().flat_map(move |ring| {
            let base = vertex_base;
            vertex_base += ring.points.len(); // the total was checked above
            (0..ring.points.len()).map(move |i| {
                let next = (i + 1) % ring.points.len();
                (ring.points[i], ring.points[next], [base + i, base + next])
            })
        }),
        expansion,
        copies,
        budget,
    )
}

fn reserve_edges(
    count: usize,
    edges: impl Iterator<Item = (Point, Point, [usize; 2])>,
    expansion: i64,
    copies: u64,
    budget: &mut WorkBudget,
) -> Result<()> {
    edge_demand(count, edges, expansion, copies, budget)?.reserve(budget)
}

fn edge_demand(
    count: usize,
    edges: impl Iterator<Item = (Point, Point, [usize; 2])>,
    expansion: i64,
    copies: u64,
    budget: &mut WorkBudget,
) -> Result<BackendDemand> {
    let padding = expansion.checked_add(2).ok_or_else(allocation_overflow)?;
    envelope_demand(
        count,
        edges.map(|(a, b, vertices)| {
            Ok(EdgeCandidate {
                bounds: edge_envelope(a, b, padding)?,
                segment: (expansion == 0 && copies == 1).then_some([a, b]),
                vertices: (expansion == 0 && copies == 1).then_some(vertices),
            })
        }),
        expansion,
        copies,
        budget,
    )
}

fn edge_envelope(a: Point, b: Point, padding: i64) -> Result<EdgeEnvelope> {
    Ok(EdgeEnvelope {
        min_x: a
            .x
            .min(b.x)
            .checked_sub(padding)
            .ok_or_else(allocation_overflow)?,
        max_x: a
            .x
            .max(b.x)
            .checked_add(padding)
            .ok_or_else(allocation_overflow)?,
        min_y: a
            .y
            .min(b.y)
            .checked_sub(padding)
            .ok_or_else(allocation_overflow)?,
        max_y: a
            .y
            .max(b.y)
            .checked_add(padding)
            .ok_or_else(allocation_overflow)?,
    })
}

#[cfg(test)]
fn reserve_offset(
    polygons: &PolygonSet,
    delta: i64,
    expansion: i64,
    budget: &mut WorkBudget,
) -> Result<()> {
    if delta == 0 {
        return reserve_backend(polygons.rings(), 0, 1, budget);
    }
    let count = polygons.rings().try_fold(0usize, |n, r| {
        n.checked_add(r.points.len())
            .ok_or_else(allocation_overflow)
    })?;
    reserve_envelopes(
        count,
        polygons.rings().flat_map(|ring| {
            (0..ring.points.len()).map(move |i| {
                let a = offset_join_envelope(ring, i, delta, expansion)?;
                let b = offset_join_envelope(ring, (i + 1) % ring.points.len(), delta, expansion)?;
                // Two edges can lie inside join i; the third connects its last
                // point to join i+1. Their endpoint hull is inside this box.
                Ok(EdgeCandidate {
                    bounds: EdgeEnvelope {
                        min_x: a.min_x.min(b.min_x),
                        max_x: a.max_x.max(b.max_x),
                        min_y: a.min_y.min(b.min_y),
                        max_y: a.max_y.max(b.max_y),
                    },
                    segment: None,
                    vertices: None,
                })
            })
        }),
        expansion,
        3,
        budget,
    )
}

fn try_finish_stroke_raw(
    raw: clipper2_rust::RawOffset64,
    mandatory: bool,
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<Option<clipper2_rust::Paths64>> {
    budget.temporary(|budget| {
        let demand = PolygonSet::actual_path_demand(raw.paths.iter(), policy, budget, false)?;
        if !demand.admitted(budget)? && !mandatory {
            return Ok((None, 0));
        }
        // A one-segment leaf has no smaller construction. Its unmet demand is
        // a real resource error; it must never escape as unsupported geometry.
        demand.reserve(budget).map_err(|mut failure| {
            failure.message = format!(
                "Round-stroke cleanup ({} raw paths, mandatory={mandatory}): {}",
                raw.paths.len(),
                failure.message
            );
            failure
        })?;
        let output = execute_backend(budget, |meter| {
            clipper2_rust::finish_raw_offset_budgeted(raw, meter)
        })?;
        let retained = paths_capacity_bytes(&output)?;
        Ok((Some(output), retained))
    })
}

fn try_closed_round_stroke(
    paths: &clipper2_rust::Paths64,
    points: u64,
    radius: i64,
    certificate: &JoinedRoundCertificate,
    policy: &AccuracyPolicy,
    budget: &mut WorkBudget,
) -> Result<Option<clipper2_rust::Paths64>> {
    budget.temporary(|budget| {
        let bytes =
            joined_round_generation_bytes(points, paths.len() as u64, certificate.raw_points)?;
        if !budget
            .admits_temporary_bytes(bytes.checked_add(256).ok_or_else(allocation_overflow)?)?
        {
            return Ok((None, 0));
        }
        let raw = budget.temporary(|budget| {
            budget.charge(bytes, 0)?;
            let raw = execute_backend(budget, |meter| {
                clipper2_rust::generate_raw_joined_round_offset_budgeted(
                    paths,
                    radius as f64,
                    certificate.backend_tolerance_ticks,
                    meter,
                )
            })?;
            let retained = paths_capacity_bytes(&raw.paths)?;
            Ok((raw, retained))
        })?;
        let output = try_finish_stroke_raw(raw, false, policy, budget)?;
        let retained = output
            .as_ref()
            .map(paths_capacity_bytes)
            .transpose()?
            .unwrap_or(0);
        Ok((output, retained))
    })
}

/// Planned decomposition of the SAME nominal round stroke. Each chain contains
/// consecutive original segments, with round endpoint disks. The union of those
/// chains equals the closed path's disk stroke: no chord between chain endpoints
/// is introduced, and segment [last,first] occurs once in the index partition.
/// Raw concave spikes die at each admitted leaf cleanup instead of accumulating
/// in one oversized arena. Work from a declined admission is never refunded.
struct RoundChainPlan<'a> {
    certificate: &'a JoinedRoundCertificate,
    radius: i64,
    policy: &'a AccuracyPolicy,
    cap_points: u64,
    error_mm: f64,
}
impl RoundChainPlan<'_> {
    fn attempt(
        &self,
        path: &clipper2_rust::Path64,
        start: usize,
        edges: usize,
        budget: &mut WorkBudget,
    ) -> Result<Option<clipper2_rust::Paths64>> {
        budget.temporary(|budget| {
            let points = edges.checked_add(1).ok_or_else(allocation_overflow)?;
            let raw_points = (edges as u64 - 1)
                .checked_mul(self.certificate.per_vertex_points)
                .and_then(|n| n.checked_add(self.cap_points))
                .ok_or_else(allocation_overflow)?;
            let bytes = joined_round_generation_bytes(points as u64, 1, raw_points)?;
            if !budget
                .admits_temporary_bytes(bytes.checked_add(256).ok_or_else(allocation_overflow)?)?
                && edges > 1
            {
                return Ok((None, 0));
            }
            let raw = budget.temporary(|budget| {
                // The linear model includes the explicit caller chain copy in
                // place of Joined's reverse-path clone. All copies and both
                // caps are reserved before any Vec is created.
                budget.charge(bytes, 0)?;
                let mut chain = Vec::new();
                chain
                    .try_reserve_exact(points)
                    .map_err(|_| allocation_overflow())?;
                for i in 0..points {
                    budget.charge(0, 1)?;
                    chain.push(path[(start + i) % path.len()]);
                }
                let input = vec![chain];
                let raw = execute_backend(budget, |meter| {
                    clipper2_rust::generate_raw_open_round_offset_budgeted(
                        &input,
                        self.radius as f64,
                        self.certificate.backend_tolerance_ticks,
                        meter,
                    )
                })?;
                let retained = paths_capacity_bytes(&raw.paths)?;
                Ok((raw, retained))
            })?;
            let output = try_finish_stroke_raw(raw, edges == 1, self.policy, budget)?;
            let retained = output
                .as_ref()
                .map(paths_capacity_bytes)
                .transpose()?
                .unwrap_or(0);
            Ok((output, retained))
        })
    }
    fn chain(
        &self,
        path: &clipper2_rust::Path64,
        start: usize,
        edges: usize,
        budget: &mut WorkBudget,
    ) -> Result<(clipper2_rust::Paths64, f64)> {
        budget.temporary(|budget| {
            let output = if let Some(output) = self.attempt(path, start, edges, budget)? {
                (output, self.error_mm)
            } else {
                // Only an admission decision reaches here. Every fallible work,
                // allocation, timeout, cancellation and backend call used '?'.
                self.split(path, start, edges, budget)?
            };
            let retained = paths_capacity_bytes(&output.0)?;
            Ok((output, retained))
        })
    }
    fn split(
        &self,
        path: &clipper2_rust::Path64,
        start: usize,
        edges: usize,
        budget: &mut WorkBudget,
    ) -> Result<(clipper2_rust::Paths64, f64)> {
        budget.temporary(|budget| {
            budget.charge(0, 1)?;
            if edges < 2 {
                return Err(error(
                    "resource_budget",
                    "A one-segment round stroke cannot be subdivided further.",
                ));
            }
            let middle = edges / 2;
            let left = self.chain(path, start, middle, budget)?;
            let right = self.chain(path, start + middle, edges - middle, budget)?;
            let output = self.merge(left, right, budget)?;
            let retained = paths_capacity_bytes(&output.0)?;
            Ok((output, retained))
        })
    }
    fn path_set(
        &self,
        paths: &[clipper2_rust::Path64],
        budget: &mut WorkBudget,
    ) -> Result<(clipper2_rust::Paths64, f64)> {
        budget.temporary(|budget| {
            budget.charge(0, 1)?;
            let output = if paths.len() == 1 {
                // The whole closed construction was already declined. Begin
                // with two open chains instead of regenerating its raw spikes.
                self.split(&paths[0], 0, paths[0].len(), budget)?
            } else {
                let middle = paths.len() / 2;
                let left = self.path_set(&paths[..middle], budget)?;
                let right = self.path_set(&paths[middle..], budget)?;
                self.merge(left, right, budget)?
            };
            let retained = paths_capacity_bytes(&output.0)?;
            Ok((output, retained))
        })
    }
    fn merge(
        &self,
        left: (clipper2_rust::Paths64, f64),
        right: (clipper2_rust::Paths64, f64),
        budget: &mut WorkBudget,
    ) -> Result<(clipper2_rust::Paths64, f64)> {
        let error_mm = (left.1.max(right.1) + 2. * self.policy.quantum_mm).next_up();
        if !error_mm.is_finite() || error_mm > self.policy.max_boundary_error_mm {
            return Err(error(
                "numeric_uncertainty",
                "Round-chain union exceeds its boundary allowance.",
            ));
        }
        let output =
            PolygonSet::union_generated_pair_paths(&left.0, &right.0, self.policy, budget)?;
        Ok((output, error_mm))
    }
}

struct JoinedRoundCertificate {
    backend_tolerance_ticks: f64,
    arc_error_ticks: f64,
    float_error_ticks: f64,
    raw_points: u64,
    per_vertex_points: u64,
    // Two positive semicircle caps: raw point count and floating error.
    caps: Option<(u64, f64)>,
}

// Independent Taylor enclosure used to certify the host's transcendental
// results instead of assuming an undocumented libm ULP guarantee. For |x|<=pi,
// 20 terms leave <pi^40/40! (<1e-27) remainder; the sums of absolute terms are
// <cosh(pi)<12. Fewer than 256 rounded operations, including term recurrence,
// fit 4096*EPSILON absolute error with ample room for accumulated term errors.
const ROUND_TRIG_ERROR: f64 = 4096. * f64::EPSILON;
fn round_trig_polynomial(x: f64) -> (f64, f64) {
    let xx = x * x;
    let (mut sin, mut cos) = (x, 1.);
    let (mut s, mut c) = (x, 1.);
    for k in 1..20 {
        let j = (2 * k) as f64;
        s *= -xx / (j * (j + 1.));
        c *= -xx / ((j - 1.) * j);
        sin += s;
        cos += c;
    }
    (sin, cos)
}

fn joined_round_certificate(
    paths: &clipper2_rust::Paths64,
    radius: i64,
    requested_tolerance: f64,
    largest_coordinate: u64,
    budget: &mut WorkBudget,
) -> Result<Option<JoinedRoundCertificate>> {
    use std::f64::consts::{PI, TAU};
    let r = radius as f64;
    // Reserve one part per million of the requested ARC allowance for the
    // verified floating calculations. This is a tighter backend approximation,
    // not permission to enlarge the requested tolerance. Certify the achieved
    // bound below, including the pinned radius*pi subdivision cap.
    let tolerance = requested_tolerance * (1. - 1e-6);
    if tolerance <= 1e-12 {
        // Below this threshold the pinned backend silently selects its default.
        return Ok(None);
    }
    let steps_360 = (PI / (1. - tolerance.min(r) / r).acos()).min(r * PI);
    let h = TAU / steps_360;
    let steps_per_rad = steps_360 / TAU;
    if !h.is_finite() || h <= 0. || h > PI || !steps_per_rad.is_finite() {
        return Ok(None);
    }
    budget.charge(0, 512)?;
    let (s, c) = (h.sin(), h.cos());
    let (cert_s, cert_c) = round_trig_polynomial(h);
    let matrix_error = (s - cert_s).abs() + (c - cert_c).abs() + 2. * ROUND_TRIG_ERROR;
    if !matrix_error.is_finite() || matrix_error > 1e-6 {
        return Ok(None);
    }
    let quarter_sin = round_trig_polynomial(h / 4.).0.abs() + ROUND_TRIG_ERROR;
    // Stable sagitta identity: r*(1-cos(h/2)) = 2*r*sin(h/4)^2.
    let arc_error = 2. * r * quarter_sin * quarter_sin * (1. + 8. * f64::EPSILON);
    let normal = |a: clipper2_rust::Point64, b: clipper2_rust::Point64| {
        // Differences are exact integers <=2e9, hence exactly representable.
        // Two squares, addition, sqrt, reciprocal and multiplication give a
        // vector error below 16*EPSILON (no underflow/overflow or zero edge).
        let (dx, dy) = ((b.x - a.x) as f64, (b.y - a.y) as f64);
        let inverse = 1. / (dx * dx + dy * dy).sqrt();
        [dy * inverse, -dx * inverse]
    };
    let certify_angle = |sin: f64, cos: f64| -> Option<(u64, f64)> {
        let angle = sin.atan2(cos).abs();
        if !angle.is_finite() || angle > PI {
            return None;
        }
        let (cert_s, cert_c) = round_trig_polynomial(angle);
        let direction_error = (cert_s - sin.abs()).abs()
            + (cert_c - cos).abs()
            + 2. * ROUND_TRIG_ERROR
            + 64. * f64::EPSILON;
        if direction_error > 1e-6 {
            return None;
        }
        // Unit-vector chord error e<1e-6 bounds angle error by 2e; use 4e
        // to include normalization and the rounded comparison arithmetic.
        let angle_error = 4. * direction_error;
        let steps = (steps_per_rad * angle).ceil();
        if !steps.is_finite() || steps < 0. || steps > i32::MAX as f64 {
            return None;
        }
        let last_angle = (steps - 1.).max(0.) * h;
        if last_angle > angle + angle_error || angle - last_angle > h + angle_error {
            return None;
        }
        // A matrix application introduces <=matrix_error+16eps vector
        // error. For m*d<=1/8, (1+d)^m-1 <=2*m*d. Normal construction,
        // uncertain final angle/last-step comparisons and coordinate addition
        // are separate terms (two angle-error allowances cover both ends).
        let drift = steps * (matrix_error + 16. * f64::EPSILON);
        if drift > 0.125 {
            return None;
        }
        let error = r * (32. * f64::EPSILON + 2. * drift + 2. * angle_error)
            + 8. * f64::EPSILON * (largest_coordinate as f64 + r);
        Some((steps as u64, error))
    };
    // Caps always use a positive PI turn; they do not enter offset_point's
    // negative-near-reversal branch. Their full rotation needs its OWN bound.
    budget.charge(0, 256)?;
    let caps = certify_angle(0., -1.).and_then(|(steps, error)| {
        (error.is_finite() && arc_error + error <= requested_tolerance)
            .then_some((2 * (steps + 1), error))
    });
    let mut float_error: f64 = 0.;
    let mut per_vertex_points = 0u64;
    let mut raw_points = 0u64;
    for path in paths {
        for i in 0..path.len() {
            budget.charge(0, 256)?;
            let a = normal(path[(i + path.len() - 1) % path.len()], path[i]);
            let b = normal(path[i], path[(i + 1) % path.len()]);
            let sin = (b[1] * a[0] - a[1] * b[0]).clamp(-1., 1.);
            let cos = b[0] * a[0] + b[1] * a[1];
            // Joined executes both windings. A negative near-reversal bypasses
            // the concave branch at cos<=-.999, yet do_round rotates positively.
            // Reject either winding's hazard, including a rounding guard; do
            // not change offset.rs or attach a spurious large error certificate.
            if cos <= -0.999 + 64. * f64::EPSILON {
                return Ok(None);
            }
            let Some((steps, error)) = certify_angle(sin, cos) else {
                return Ok(None);
            };
            float_error = float_error.max(error);
            // Each traversal emits either three concave points or m+1 round
            // points. Count BOTH directions, even for straight/concave joins.
            let per_direction = (steps + 1).max(3);
            per_vertex_points = per_vertex_points.max(2 * per_direction);
            raw_points = raw_points
                .checked_add(
                    per_direction
                        .checked_mul(2)
                        .ok_or_else(allocation_overflow)?,
                )
                .ok_or_else(allocation_overflow)?;
        }
    }
    if !arc_error.is_finite()
        || !float_error.is_finite()
        || arc_error + float_error > requested_tolerance
    {
        return Ok(None);
    }
    Ok(Some(JoinedRoundCertificate {
        backend_tolerance_ticks: tolerance,
        arc_error_ticks: arc_error,
        float_error_ticks: float_error,
        raw_points,
        per_vertex_points,
        caps,
    }))
}

/// Pinned Joined generation, BEFORE any ClipperOffset allocation. The group
/// input, current path and reversed path are three input copies; normals need
/// one extra slot and can grow. Eight input slots per vertex cover all of these
/// and their reallocation peaks. Open chains substitute their explicit caller
/// chain copy for the Joined reverse clone. Raw paths have <=raw_points total vertices and
/// <=2*paths Vecs; 3*(len+4) per Vec covers geometric growth/live reallocation,
/// including minimum capacity. Outer vectors and group/engine headers are
/// separate. Cleanup is reserved later from actual edges, never these bounds.
fn joined_round_generation_bytes(points: u64, paths: u64, raw_points: u64) -> Result<u64> {
    let points = points
        .checked_add(4)
        .and_then(|n| n.checked_mul(8))
        .ok_or_else(allocation_overflow)?;
    let raw = paths
        .checked_mul(8)
        .and_then(|n| n.checked_add(raw_points))
        .and_then(|n| n.checked_add(4))
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(allocation_overflow)?;
    let bytes = points
        .checked_add(raw)
        .and_then(|n| n.checked_mul(std::mem::size_of::<clipper2_rust::Point64>() as u64))
        .and_then(|b| {
            paths
                .checked_add(4)
                .and_then(|n| {
                    n.checked_mul(8 * std::mem::size_of::<clipper2_rust::Path64>() as u64)
                })
                .and_then(|p| b.checked_add(p))
        })
        .and_then(|b| b.checked_add(8192))
        .ok_or_else(allocation_overflow)?;
    Ok(bytes)
}

/// The raw closed Miter/Square stage has no intersection arena. Each source
/// vertex emits at most three raw points. Group input, caller paths, one current
/// path clone and normals coexist with raw output; 32 Point64 slots per source
/// vertex cover these arrays, geometric Vec growth and reallocation peaks.
/// Outer path buffers and the engine/group headers have their own allowance.
/// Cleanup is reserved separately from its ACTUAL generated edges.
fn reserve_offset_generation(polygons: &PolygonSet, budget: &mut WorkBudget) -> Result<()> {
    let mut points = 0u64;
    let mut rings = 0u64;
    for ring in polygons.rings() {
        budget.charge(0, 1)?;
        points = points
            .checked_add(ring.points.len() as u64)
            .ok_or_else(allocation_overflow)?;
        rings = rings.checked_add(1).ok_or_else(allocation_overflow)?;
    }
    let point_slot = 32 * std::mem::size_of::<clipper2_rust::Point64>() as u64;
    let ring_slot = 16 * std::mem::size_of::<clipper2_rust::Path64>() as u64;
    let bytes = points
        .checked_add(4)
        .and_then(|n| n.checked_mul(point_slot))
        .and_then(|bytes| {
            rings
                .checked_add(4)
                .and_then(|n| n.checked_mul(ring_slot))
                .and_then(|headers| bytes.checked_add(headers))
        })
        .and_then(|bytes| bytes.checked_add(8192))
        .ok_or_else(allocation_overflow)?;
    budget.charge(bytes, points)
}

/// Conservative join enclosure; this constructs no manufacturing geometry.
/// For normals separated by <=90 degrees, the miter has length <=sqrt(2)|d|.
/// Every square join is a clipping of that miter, and a concave join consists of
/// the source point plus the two perpendicular offset points. Therefore the
/// box of {p, p+d*n_prev, p+d*n_next, miter} encloses *every* supported join,
/// without duplicating Clipper's concavity/near-straight/miter-limit decisions.
/// For sharper or numerically ambiguous turns retain the full policy envelope.
#[cfg(test)]
fn offset_join_envelope(ring: &Ring, i: usize, delta: i64, expansion: i64) -> Result<EdgeEnvelope> {
    let len = ring.points.len();
    let p = ring.points[i];
    let previous = ring.points[(i + len - 1) % len];
    let next = ring.points[(i + 1) % len];
    let normal = |a: Point, b: Point| {
        let dx = (b.x - a.x) as f64;
        let dy = (b.y - a.y) as f64;
        let inverse = 1. / (dx * dx + dy * dy).sqrt();
        [dy * inverse, -dx * inverse]
    };
    let a = normal(previous, p);
    let b = normal(p, next);
    let cosine = a[0] * b[0] + a[1] * b[1];
    if !cosine.is_finite() || cosine < 0. {
        return edge_envelope(
            p,
            p,
            expansion.checked_add(2).ok_or_else(allocation_overflow)?,
        );
    }
    let d = delta as f64;
    let miter = d / (1. + cosine);
    let offsets = [
        [0., 0.],
        [d * a[0], d * a[1]],
        [d * b[0], d * b[1]],
        [(a[0] + b[0]) * miter, (a[1] + b[1]) * miter],
    ];
    let bounds = |origin: i64, axis: usize| -> Result<(i64, i64)> {
        let low = offsets.iter().map(|v| v[axis]).fold(0., f64::min) + origin as f64;
        let high = offsets.iter().map(|v| v[axis]).fold(0., f64::max) + origin as f64;
        if !low.is_finite() || !high.is_finite() || low < i64::MIN as f64 || high >= i64::MAX as f64
        {
            return Err(allocation_overflow());
        }
        // Unit normals use bounded integer differences and a stable denominator
        // >=1. At the <=1e9 working range, floating error is far below one tick.
        // Outward floor/ceil plus two ticks cover it and backend integer rounding.
        Ok((
            (low.floor() as i64)
                .checked_sub(2)
                .ok_or_else(allocation_overflow)?,
            (high.ceil() as i64)
                .checked_add(2)
                .ok_or_else(allocation_overflow)?,
        ))
    };
    let (min_x, max_x) = bounds(p.x, 0)?;
    let (min_y, max_y) = bounds(p.y, 1)?;
    Ok(EdgeEnvelope {
        min_x,
        max_x,
        min_y,
        max_y,
    })
}

/// True when two actual segments intersect or approach within four ticks in
/// L-infinity distance. Each original reservation envelope has two ticks of
/// construction padding, so four retains the sum of both rounding allowances.
///
/// For disjoint segments, a closest pair in any norm can be chosen with at
/// least one endpoint: independent directions permit descent toward zero from
/// an interior pair; parallel directions permit sliding to an endpoint at the
/// same distance. Thus four exact segment/endpoint-square tests suffice. No
/// floating distance, zero-tolerance intersection filter or source snap is used.
fn possible_rounded_contact([a, b]: [Point; 2], [c, d]: [Point; 2]) -> bool {
    if touches(a, b, c, d) {
        return true;
    }
    fn near_endpoint(a: Point, b: Point, p: Point) -> bool {
        // Input coordinates have already passed the <=1e9 tick range check.
        let lo = Point {
            x: p.x - 4,
            y: p.y - 4,
        };
        let hi = Point {
            x: p.x + 4,
            y: p.y + 4,
        };
        if a.x.max(b.x) < lo.x || a.x.min(b.x) > hi.x || a.y.max(b.y) < lo.y || a.y.min(b.y) > hi.y
        {
            return false;
        }
        let inside = |v: Point| lo.x <= v.x && v.x <= hi.x && lo.y <= v.y && v.y <= hi.y;
        if inside(a) || inside(b) {
            return true;
        }
        let bottom_right = Point { x: hi.x, y: lo.y };
        let top_left = Point { x: lo.x, y: hi.y };
        touches(a, b, lo, bottom_right)
            || touches(a, b, bottom_right, hi)
            || touches(a, b, hi, top_left)
            || touches(a, b, top_left, lo)
    }
    near_endpoint(a, b, c)
        || near_endpoint(a, b, d)
        || near_endpoint(c, d, a)
        || near_endpoint(c, d, b)
}

/// An existing path vertex is already one of the `n` input incidences in
/// backend_bytes. In pinned engine.rs, update_edge_into_ael advances through
/// ordinary vertices; insert_local_minima_into_ael/add_local_min_poly and
/// do_maxima/add_local_max_poly handle extrema. add_out_pt reuses the current
/// endpoint. These are not two extra split incidences for an edge intersection.
///
/// Nonzero rays at least 90 degrees apart meet only at that shared vertex.
/// Acute noncollinear rays are also structural in two pinned-engine cases:
/// * At a strict local minimum (screen Y), both edges have the same integer
///   bot. top_x evaluates both from that origin and the same Y displacement;
///   slope evaluation and rounding preserve their order. add_local_min_poly
///   allocates one record and one point, covered by the existing n incidence.
/// * At a strict monotone vertex the old/new segments occupy disjoint open Y
///   intervals; update_edge_into_ael advances the same active edge through it.
/// Acute maxima retain k because top_x uses different bottom anchors there.
/// Acute horizontal joins, collinear folds/overlaps, zero edges, cross-path
/// coincidences and all nonadjacent near contacts also retain k. Adjacency
/// requires input identity AND coordinates; unknown offset groups cannot use it.
fn ordinary_structural_join(a: &EdgeCandidate, b: &EdgeCandidate) -> bool {
    let (Some(first), Some(second), Some(ai), Some(bi)) =
        (a.segment, b.segment, a.vertices, b.vertices)
    else {
        return false;
    };
    for i in 0..2 {
        for j in 0..2 {
            if ai[i] != bi[j] || first[i] != second[j] {
                continue;
            }
            let p = first[i];
            let u = first[1 - i];
            let v = second[1 - j];
            if u == p || v == p {
                return false;
            }
            let ux = i128::from(u.x - p.x);
            let uy = i128::from(u.y - p.y);
            let vx = i128::from(v.x - p.x);
            let vy = i128::from(v.y - p.y);
            let dot = ux * vx + uy * vy;
            let cross = ux * vy - uy * vx;
            let acute_structural =
                cross != 0 && u.y != p.y && v.y != p.y && (u.y < p.y || v.y < p.y);
            return dot <= 0 || acute_structural;
        }
    }
    false
}

#[cfg(test)]
fn reserve_envelopes(
    count: usize,
    boxes: impl Iterator<Item = Result<EdgeCandidate>>,
    expansion: i64,
    copies: u64,
    budget: &mut WorkBudget,
) -> Result<()> {
    envelope_demand(count, boxes, expansion, copies, budget)?.reserve(budget)
}

fn envelope_demand(
    count: usize,
    boxes: impl Iterator<Item = Result<EdgeCandidate>>,
    expansion: i64,
    copies: u64,
    budget: &mut WorkBudget,
) -> Result<BackendDemand> {
    use std::mem::size_of;
    let n = (count as u64)
        .checked_mul(copies)
        .ok_or_else(allocation_overflow)?;
    // Only scalar contact counts escape. The index is destroyed before any
    // backend arena is reserved or allocated; work remains cumulative.
    let (k, structural_joins) = budget.temporary(|budget| {
        // The index and each candidate test are charged as performed. The patched
        // backend meters its actual loops against the same remaining work budget.
        budget.charge(
            (count as u64)
                .checked_mul(size_of::<EdgeCandidate>() as u64)
                .ok_or_else(allocation_overflow)?,
            1,
        )?;
        let mut envelopes = Vec::new();
        envelopes
            .try_reserve_exact(count)
            .map_err(|_| allocation_overflow())?;
        for envelope in boxes {
            budget.charge(0, 1)?;
            envelopes.push(envelope?);
        }
        budget.charge(
            0,
            (count as u64)
                .checked_mul(u64::from(count.max(1).ilog2()) + 1)
                .ok_or_else(allocation_overflow)?,
        )?;
        envelopes.sort_unstable_by_key(|b| {
            (
                b.bounds.min_x,
                b.bounds.min_y,
                b.bounds.max_x,
                b.bounds.max_y,
            )
        });
        budget.checkpoint()?;
        let pair_weight = copies.checked_mul(copies).ok_or_else(allocation_overflow)?;
        let mut k = (count as u64)
            .checked_mul(
                copies
                    .checked_mul(copies - 1)
                    .ok_or_else(allocation_overflow)?
                    / 2,
            )
            .ok_or_else(allocation_overflow)?;
        let mut structural_joins = 0u64;
        // A closed-box sweep counts each unordered pair once, keeping O(n) memory.
        // Highly overlapping projections can still take O(n²) work, charged as it
        // happens. No quadratic candidate list is retained.
        for (i, a) in envelopes.iter().enumerate() {
            for b in &envelopes[i + 1..] {
                budget.charge(0, 1)?;
                if b.bounds.min_x > a.bounds.max_x {
                    break;
                }
                if a.bounds.min_y <= b.bounds.max_y && b.bounds.min_y <= a.bounds.max_y {
                    budget.charge(0, 4)?;
                    if ordinary_structural_join(a, b) {
                        structural_joins = structural_joins
                            .checked_add(1)
                            .ok_or_else(allocation_overflow)?;
                        continue;
                    }
                    if let (Some(first), Some(second)) = (a.segment, b.segment) {
                        // At most 17 exact segment predicates after the box test.
                        budget.charge(0, 17)?;
                        if !possible_rounded_contact(first, second) {
                            continue;
                        }
                    }
                    k = k.checked_add(pair_weight).ok_or_else(allocation_overflow)?;
                }
            }
        }
        Ok(((k, structural_joins), 0))
    })?;
    let bytes = backend_bytes(n, k)?;
    Ok(BackendDemand {
        count,
        n,
        k,
        structural_joins,
        bytes,
        expansion,
    })
}

/// An observed conservative arena demand, not an allocation or failed charge.
/// Computing it still consumes real predicate/sort work and bounded index
/// scratch. A planner may decline it BEFORE backend entry; it cannot suppress
/// an error from computing the demand or recover spent work/time.
struct BackendDemand {
    count: usize,
    n: u64,
    k: u64,
    structural_joins: u64,
    bytes: u64,
    expansion: i64,
}
impl BackendDemand {
    fn reserve(self, budget: &mut WorkBudget) -> Result<()> {
        let Self {
            count,
            n,
            k,
            structural_joins,
            bytes,
            expansion,
        } = self;
        budget.charge(bytes, 0).map_err(|mut failure| {
            if failure.code == "resource_budget" {
                failure.message = format!(
                    "Polygon backend reservation: source_edges={count}, raw_edges={n}, candidate_contacts={k}, structural_joins={structural_joins}, bytes={bytes}, expansion_ticks={expansion}. {}",
                    failure.message,
                );
            }
            failure
        })
    }
    fn admitted(&self, budget: &WorkBudget) -> Result<bool> {
        // execute_backend's shared meter is live alongside the reserved arena.
        let peak = self
            .bytes
            .checked_add(256)
            .ok_or_else(allocation_overflow)?;
        budget.admits_temporary_bytes(peak)
    }
}

#[cfg(test)]
mod round_chain_admission_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;
    fn work(bytes: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &ResourceBudget {
                memory_bytes: bytes,
                wall_time_seconds: 30,
                max_candidates: 1,
                max_input_bytes: 1024 * 1024,
            },
            100_000_000,
        )
        .unwrap()
    }
    #[test]
    fn cleanup_admission_preserves_original_limits_storage_and_performed_work() {
        let paths = vec![
            (0..2048)
                .map(|i| {
                    let angle = std::f64::consts::TAU * i as f64 / 2048.;
                    clipper2_rust::Point64::new(
                        (1_000_000. * angle.cos()).round_ties_even() as i64,
                        (1_000_000. * angle.sin()).round_ties_even() as i64,
                    )
                })
                .collect(),
        ];
        let policy = AccuracyPolicy::default();
        // The exact cleanup is always admitted now; it is no longer declined
        // by a byte allowance. Its full geometry is independently exercised by
        // the retained dense-circle wall test.
        let mut b = work(128 * 1024 * 1024);
        let certificate = joined_round_certificate(&paths, 21000, 100., 1_000_000, &mut b)
            .unwrap()
            .unwrap();
        let output = try_closed_round_stroke(&paths, 2048, 21000, &certificate, &policy, &mut b)
            .unwrap()
            .expect("the exact cleanup is admitted");
        assert!(!output.is_empty());
        assert!(paths_capacity_bytes(&output).unwrap() > 0);
    }
    #[test]
    fn single_segment_chain_cannot_hide_memory_or_cancel_failure_as_ineligibility() {
        let path = vec![
            clipper2_rust::Point64::new(0, 0),
            clipper2_rust::Point64::new(1_000_000, 0),
            clipper2_rust::Point64::new(1_000_000, 1_000_000),
            clipper2_rust::Point64::new(0, 1_000_000),
        ];
        let policy = AccuracyPolicy::default();
        let certificate = joined_round_certificate(
            &vec![path.clone()],
            21000,
            100.,
            1_000_000,
            &mut work(1024 * 1024),
        )
        .unwrap()
        .unwrap();
        let plan = RoundChainPlan {
            certificate: &certificate,
            radius: 21000,
            policy: &policy,
            cap_points: certificate.caps.unwrap().0,
            error_mm: 0.002,
        };
        let mut cancelled = work(1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            plan.chain(&path, 0, 1, &mut cancelled).unwrap_err().code,
            "cancelled"
        );
    }
}

#[cfg(test)]
mod validation_index_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;

    #[test]
    fn half_grid_containment_probes_are_exact_across_winding_and_coordinate_range() {
        for shift in [-999_999_998_i64, 0, 999_999_997] {
            let point = |x, y| Point {
                x: x + shift,
                y: y + shift,
            };
            let mut outer = Ring {
                points: vec![
                    point(0, 0),
                    point(1, 0),
                    point(2, 1),
                    point(1, 2),
                    point(0, 1),
                ],
            };
            for _ in 0..2 {
                assert_eq!(contains(&outer, point(0, 1)), 0);
                // The true midpoint (0.5, 1) is inside; rounding its X down
                // would land on the boundary and lose the needed witness.
                assert_eq!(contains_edge_midpoint(&outer, point(0, 0), point(1, 2)), 1);
                assert_eq!(
                    contains_edge_midpoint(&outer, point(-1, 0), point(0, 1)),
                    -1
                );
                assert_eq!(contains_edge_midpoint(&outer, point(0, 0), point(1, 0)), 0);
                outer.points.reverse();
            }
        }
    }

    fn work(bytes: u64, units: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &ResourceBudget {
                memory_bytes: bytes,
                wall_time_seconds: 30,
                max_candidates: 1,
                max_input_bytes: 1024 * 1024,
            },
            units,
        )
        .unwrap()
    }
    fn ring(points: &[(i64, i64)]) -> Ring {
        Ring {
            points: points.iter().map(|&(x, y)| Point { x, y }).collect(),
        }
    }
    fn square(x: i64, y: i64, size: i64, hole: bool) -> Ring {
        let mut r = ring(&[(x, y), (x + size, y), (x + size, y + size), (x, y + size)]);
        if hole {
            r.points.reverse();
        }
        r
    }
    fn circle(cx: i64, cy: i64, radius: i64, sides: usize, hole: bool) -> Ring {
        let mut points: Vec<_> = (0..sides)
            .map(|i| {
                let angle = std::f64::consts::TAU * i as f64 / sides as f64;
                Point {
                    x: cx + (radius as f64 * angle.cos()).round() as i64,
                    y: cy + (radius as f64 * angle.sin()).round() as i64,
                }
            })
            .collect();
        if hole {
            points.reverse();
        }
        Ring { points }
    }

    #[test]
    fn edge_candidates_and_contact_order_match_exhaustive_integer_checks() {
        let rings = [
            square(0, 0, 100, false),
            square(50, 50, 100, false),
            square(100, 100, 40, false), // vertex tangent
            square(100, 20, 40, false),  // shared edge
            square(20, 20, 60, true),
            square(30, 30, 20, false), // cavity and island
            ring(&[
                (0, 0),
                (100, 0),
                (100, 100),
                (70, 100),
                (70, 30),
                (30, 30),
                (30, 100),
                (0, 100),
            ]),
            square(40, 40, 20, false), // separate component inside the opening
            ring(&[(0, 0), (100, 100), (0, 100), (100, 0)]), // proper self crossing
            ring(&[(0, 0), (100, 0), (50, 0), (50, 100), (0, 100)]), // collinear fold
            circle(50, 50, 60, 64, false),
            circle(170, 50, 60, 64, false),
        ];
        let mut budget = work(32 * 1024 * 1024, 5_000_000);
        for indexed in &rings {
            let index = ValidationEdgeIndex::new(indexed, &mut budget).unwrap();
            let mut candidates = Vec::with_capacity(indexed.points.len());
            for query in &rings {
                let mut exhaustive_contacts = Vec::new();
                let mut indexed_contacts = Vec::new();
                for a in 0..query.points.len() {
                    let p = query.points[a];
                    let q = query.points[(a + 1) % query.points.len()];
                    index
                        .query(
                            validation_edge_bounds(query, a),
                            &mut candidates,
                            &mut budget,
                        )
                        .unwrap();
                    let expected: Vec<_> = (0..indexed.points.len())
                        .filter(|&b| {
                            let r = indexed.points[b];
                            let s = indexed.points[(b + 1) % indexed.points.len()];
                            p.x.min(q.x) <= r.x.max(s.x)
                                && r.x.min(s.x) <= p.x.max(q.x)
                                && p.y.min(q.y) <= r.y.max(s.y)
                                && r.y.min(s.y) <= p.y.max(q.y)
                        })
                        .collect();
                    assert_eq!(candidates, expected, "closed bounds at query edge {a}");
                    for b in 0..indexed.points.len() {
                        if touches(
                            p,
                            q,
                            indexed.points[b],
                            indexed.points[(b + 1) % indexed.points.len()],
                        ) {
                            exhaustive_contacts.push((a, b));
                        }
                    }
                    for &b in &candidates {
                        if touches(
                            p,
                            q,
                            indexed.points[b],
                            indexed.points[(b + 1) % indexed.points.len()],
                        ) {
                            indexed_contacts.push((a, b));
                        }
                    }
                }
                assert_eq!(indexed_contacts, exhaustive_contacts);
            }
        }
    }

    #[test]
    fn validation_preserves_exhaustive_first_self_error_and_contact_rules() {
        let policy = AccuracyPolicy::default();
        for r in [
            ring(&[
                (0, 0),
                (100, 100),
                (0, 100),
                (100, 0),
                (200, 0),
                (200, 100),
                (200, 100),
            ]),
            ring(&[(0, 0), (0, 0), (100, 100), (0, 100), (100, 0)]),
            ring(&[(0, 0), (100, 0), (100, 100), (50, 0), (0, 100)]),
        ] {
            let n = r.points.len();
            let mut first = None;
            'edges: for i in 0..n {
                if r.points[i] == r.points[(i + 1) % n] {
                    first = Some(("collapsed_edge", None));
                    break;
                }
                for j in i + 1..n {
                    if (i + 1) % n == j || (j + 1) % n == i {
                        continue;
                    }
                    if touches(
                        r.points[i],
                        r.points[(i + 1) % n],
                        r.points[j],
                        r.points[(j + 1) % n],
                    ) {
                        first = Some(("self_intersecting_contour", Some((i, j))));
                        break 'edges;
                    }
                }
            }
            let (code, pair) = first.expect("fixture has an exhaustive defect");
            let failure =
                PolygonSet::from_rings(vec![r], &policy, &mut work(4 * 1024 * 1024, 100_000))
                    .unwrap_err();
            assert_eq!(failure.code, code);
            if let Some((i, j)) = pair {
                assert!(
                    failure.message.contains(&format!("edges {i} ")),
                    "{failure}"
                );
                assert!(failure.message.contains(&format!("and {j} ")), "{failure}");
            }
        }
        for rings in [
            vec![square(0, 0, 100, false), square(50, 0, 100, false)],
            vec![square(0, 0, 100, false), square(0, 20, 40, true)],
            vec![
                square(0, 0, 100, false),
                square(20, 20, 20, true),
                square(40, 40, 20, true),
            ],
        ] {
            assert_eq!(
                PolygonSet::from_rings(rings, &policy, &mut work(4 * 1024 * 1024, 100_000))
                    .unwrap_err()
                    .code,
                "touching_contours"
            );
        }
        let nested = PolygonSet::from_rings(
            vec![
                square(0, 0, 100, false),
                square(20, 20, 60, true),
                square(30, 30, 20, false),
            ],
            &policy,
            &mut work(4 * 1024 * 1024, 100_000),
        )
        .unwrap();
        assert_eq!(nested.regions.len(), 2);
        assert_eq!(
            nested.regions.iter().map(|r| r.holes.len()).sum::<usize>(),
            1
        );
        assert!(nested.contains_point(Point { x: 35, y: 35 }));
        assert!(!nested.contains_point(Point { x: 25, y: 25 }));
        for rings in [
            vec![square(0, 0, 100, false), square(100, 100, 40, false)],
            vec![square(0, 0, 100, false), square(101, 0, 100, false)], // one tick gap
            vec![
                ring(&[
                    (0, 0),
                    (100, 0),
                    (100, 100),
                    (70, 100),
                    (70, 30),
                    (30, 30),
                    (30, 100),
                    (0, 100),
                ]),
                square(40, 40, 20, false),
            ],
        ] {
            assert_eq!(
                PolygonSet::from_rings(rings, &policy, &mut work(4 * 1024 * 1024, 100_000))
                    .unwrap()
                    .regions
                    .len(),
                2
            );
        }
    }

    #[test]
    fn sparse_curved_perforated_plate_keeps_every_aperture_under_bounded_work() {
        // Constructed grille-shaped software geometry, not a retained physical
        // qualification. The old outer/hole edge products alone exceed 11M;
        // this fixed 2M allowance includes building/querying the exact trees.
        let mut rings = vec![circle(0, 0, 100_000, 2048, false)];
        for y in -6..=6 {
            for x in -6..=6 {
                rings.push(circle(x * 10_000, y * 10_000, 2500, 32, true));
            }
        }
        let original = rings.clone();
        let result = PolygonSet::from_rings(
            rings,
            &AccuracyPolicy::default(),
            &mut work(32 * 1024 * 1024, 2_000_000),
        )
        .unwrap();
        assert_eq!(result.regions.len(), 1);
        assert_eq!(result.regions[0].holes.len(), 169);
        for y in -6..=6 {
            for x in -6..=6 {
                assert!(!result.contains_point(Point {
                    x: x * 10_000,
                    y: y * 10_000
                }));
            }
        }
        assert!(result.contains_point(Point { x: 5000, y: 5000 }));
        // Analytic regular-polygon areas; nearest integer vertices move <=sqrt(.5).
        // The shoelace perturbation bound is perimeter*e + vertices*e^2/2.
        let tau = std::f64::consts::TAU;
        let expected = 2048. * 100_000_f64.powi(2) * (tau / 2048.).sin() / 2.
            - 169. * 32. * 2500_f64.powi(2) * (tau / 32.).sin() / 2.;
        let e = 0.5_f64.sqrt();
        let bound = (tau * 100_000. + 169. * tau * 2500.) * e + (2048. + 169. * 32.) * e * e / 2.;
        let actual = result
            .rings()
            .map(|r| area2(&r.points).unwrap())
            .sum::<i128>() as f64
            / 2.;
        assert!(
            (actual - expected).abs() <= bound,
            "area {actual}, expected {expected} +/- {bound}"
        );
        let mut expected_rings: Vec<_> = original
            .into_iter()
            .map(|r| canonical_with_contacts(r, &[]))
            .collect();
        expected_rings.sort_by(|a, b| a.points.cmp(&b.points));
        let mut actual_rings: Vec<_> = result.rings().cloned().collect();
        actual_rings.sort_by(|a, b| a.points.cmp(&b.points));
        assert_eq!(
            actual_rings, expected_rings,
            "indexing may not rewrite source coordinates"
        );
    }

    #[test]
    fn validation_index_scratch_is_released_and_honours_cancellation() {
        let ring = circle(0, 0, 1000, 128, false);
        let bytes = 1024 * 1024;
        let mut budget = work(bytes, 100_000);
        budget
            .temporary(|b| {
                let index = ValidationEdgeIndex::new(&ring, b)?;
                assert!(!index.nodes.is_empty());
                Ok(((), 0))
            })
            .unwrap();
        let mut cancelled = work(bytes, 100_000);
        cancelled.cancel();
        assert_eq!(
            ValidationEdgeIndex::new(&ring, &mut cancelled)
                .err()
                .unwrap()
                .code,
            "cancelled"
        );
        let mut failed = work(bytes, 100_000);
        let failure = failed
            .temporary::<()>(|b| {
                let _index = ValidationEdgeIndex::new(&ring, b)?;
                Err(error(
                    "test_stop",
                    "Stop while the temporary index is live.",
                ))
            })
            .unwrap_err();
        assert_eq!(failure.code, "test_stop");
        failed.charge(bytes, 0).unwrap();
        let index = ValidationEdgeIndex::new(&ring, &mut work(bytes, 100_000)).unwrap();
        let mut candidates = Vec::with_capacity(ring.points.len());
        assert_eq!(
            index
                .query(index.nodes[0].bounds, &mut candidates, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
}

#[cfg(test)]
mod finish_diagnostic_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;

    type Reports = (Vec<usize>, Vec<usize>, Vec<(usize, usize)>);

    fn work() -> WorkBudget {
        WorkBudget::new(&ResourceBudget {
            memory_bytes: 128 * 1024 * 1024,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }

    fn rect(x: i64, y: i64, width: i64, height: i64, hole: bool) -> Ring {
        let mut points = [
            (x, y),
            (x + width, y),
            (x + width, y + height),
            (x, y + height),
        ]
        .map(|(x, y)| Point { x, y })
        .to_vec();
        if hole {
            points.reverse();
        }
        Ring { points }
    }

    fn set(rings: Vec<Ring>) -> PolygonSet {
        PolygonSet::from_rings(rings, &AccuracyPolicy::default(), &mut work()).unwrap()
    }

    // The previous finish diagnostics, using the real pinned backend and the
    // COMPLETE output for every query. Independent analytic expectations below
    // accompany parity, so agreement alone cannot bless an incorrect report.
    fn whole_output_reports(input: &PolygonSet, output: &PolygonSet) -> Reports {
        use clipper2_rust::{ClipType, FillRule, boolean_op_64};
        let clips = output.paths();
        let mut reports = (Vec::new(), Vec::new(), Vec::new());
        for (i, region) in input.regions.iter().enumerate() {
            // This test passes raw paths to the independent backend oracle;
            // it does not manufacture a partial PolygonSet with stale contacts.
            let original: clipper2_rust::Paths64 = std::iter::once(&region.outer)
                .chain(&region.holes)
                .map(|ring| {
                    ring.points
                        .iter()
                        .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                        .collect()
                })
                .collect();
            let common =
                boolean_op_64(ClipType::Intersection, FillRule::NonZero, &original, &clips);
            if common.is_empty() {
                reports.0.push(i);
            }
            let occupied = common
                .iter()
                .filter(|path| {
                    let area: i128 = (0..path.len())
                        .map(|i| {
                            let a = path[i];
                            let b = path[(i + 1) % path.len()];
                            i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y)
                        })
                        .sum();
                    area > 0
                })
                .count();
            if occupied > 1 {
                reports.1.push(i);
            }
            for (j, hole) in region.holes.iter().enumerate() {
                let void = vec![
                    hole.points
                        .iter()
                        .rev()
                        .map(|p| clipper2_rust::Point64::new(p.x, p.y))
                        .collect(),
                ];
                if boolean_op_64(ClipType::Difference, FillRule::NonZero, &void, &clips).is_empty()
                {
                    reports.2.push((i, j));
                }
            }
        }
        reports
    }

    fn check(input: &PolygonSet, output: &PolygonSet, expected: Reports) -> PolygonOperation {
        assert_eq!(
            whole_output_reports(input, output),
            expected,
            "whole-output reference"
        );
        let result = input
            .finish(output.paths(), 0., &AccuracyPolicy::default(), &mut work())
            .unwrap();
        assert_eq!(
            (
                result.vanished_input_components.clone(),
                result.split_input_components.clone(),
                result.filled_input_holes.clone()
            ),
            expected,
            "pruned reports"
        );
        assert_eq!(result.input_components, input.regions.len());
        assert_eq!(result.output_components, output.regions.len());
        assert_eq!(
            result.input_holes,
            input.regions.iter().map(|r| r.holes.len()).sum::<usize>()
        );
        assert_eq!(
            result.output_holes,
            output.regions.iter().map(|r| r.holes.len()).sum::<usize>()
        );
        assert_eq!(
            result.polygons.regions, output.regions,
            "diagnostics cannot change output geometry"
        );
        result
    }

    #[test]
    fn finish_pruning_matches_all_reports_for_cavities_islands_and_split_components() {
        let input = set(vec![
            rect(0, 0, 1000, 1000, false),
            rect(100, 100, 100, 100, true),
            rect(700, 700, 100, 100, true),
        ]);
        let output = set(vec![
            rect(0, 0, 1000, 1000, false),
            rect(700, 700, 100, 100, true),
        ]);
        check(&input, &output, (vec![], vec![], vec![(0, 0)]));
        let cache = diagnostic_output_bounds(&output, &mut work()).unwrap();
        let selected =
            diagnostic_clip_rings(&cache, &input.regions[0].holes[0], &mut work()).unwrap();
        assert_eq!(selected, vec![&output.regions[0].outer]);

        let nested = set(vec![
            rect(0, 0, 1000, 1000, false),
            rect(100, 100, 800, 800, true),
            rect(400, 400, 200, 200, false),
            rect(450, 450, 100, 100, true),
        ]);
        let mut rings = nested.rings().cloned().collect::<Vec<_>>();
        rings.push(rect(2000, 0, 100, 100, false));
        let output = set(rings);
        check(&nested, &output, (vec![], vec![], vec![]));
        let cache = diagnostic_output_bounds(&output, &mut work()).unwrap();
        let selected =
            diagnostic_clip_rings(&cache, &nested.regions[1].holes[0], &mut work()).unwrap();
        // Both enclosing rings, the island and its own cavity must survive;
        // only the remote component is irrelevant. Owner and order are fixed.
        assert_eq!(
            selected,
            vec![
                &output.regions[0].outer,
                &output.regions[0].holes[0],
                &output.regions[1].outer,
                &output.regions[1].holes[0]
            ]
        );

        let input = set(vec![
            rect(0, 0, 1000, 1000, false),
            rect(2000, 0, 1000, 1000, false),
        ]);
        let output = set(vec![
            rect(0, 0, 400, 1000, false),
            rect(600, 0, 400, 1000, false),
        ]);
        check(&input, &output, (vec![1], vec![0], vec![]));
    }

    #[test]
    fn finish_pruning_keeps_closed_touches_and_four_tick_proximity() {
        let input = set(vec![
            rect(0, 0, 1000, 1000, false),
            rect(100, 100, 100, 100, true),
        ]);
        for gap in [-4, 0, 1, 4, 5] {
            let output = set(vec![
                rect(200 + gap, 100, 50, 100, false),
                rect(5000, 0, 100, 100, false),
            ]);
            check(&input, &output, (vec![], vec![], vec![]));
            let cache = diagnostic_output_bounds(&output, &mut work()).unwrap();
            let selected =
                diagnostic_clip_rings(&cache, &input.regions[0].holes[0], &mut work()).unwrap();
            assert_eq!(selected.len(), usize::from(gap <= 4), "gap {gap}");
            if gap <= 4 {
                assert!(std::ptr::eq(selected[0], &output.regions[0].outer));
            }
        }
        let input = set(vec![rect(0, 0, 1000, 1000, false)]);
        for gap in [0, 1, 4, 5] {
            // Boundary-only contact has zero intersection area and cannot
            // prevent the original component's vanished report.
            let output = set(vec![rect(1000 + gap, 100, 100, 100, false)]);
            check(&input, &output, (vec![0], vec![], vec![]));
        }
    }

    #[test]
    fn finish_pruning_still_cleans_empty_clips_for_pinned_triangle_collapse() {
        for (scale, expected_filled) in [(1, vec![(0, 0)]), (10, vec![])] {
            let hole = Ring {
                points: [
                    (100, 100),
                    (100 + 100 * scale, 100 + 2 * scale),
                    (100 + 100 * scale, 100 + scale),
                ]
                .map(|(x, y)| Point { x, y })
                .to_vec(),
            };
            let input = set(vec![rect(0, 0, 2000, 1000, false), hole]);
            // No nearby clips, whether output is empty or a remote component.
            for output in [
                PolygonSet::empty(),
                set(vec![rect(5000, 0, 100, 100, false)]),
            ] {
                let cache = diagnostic_output_bounds(&output, &mut work()).unwrap();
                assert!(
                    diagnostic_clip_rings(&cache, &input.regions[0].holes[0], &mut work())
                        .unwrap()
                        .is_empty()
                );
                check(&input, &output, (vec![0], vec![], expected_filled.clone()));
            }
        }
    }

    #[test]
    fn finish_pruning_materializes_only_owner_and_local_hole_in_perforated_domain() {
        let mut rings = vec![rect(0, 0, 4000, 1000, false)];
        rings.extend((0..16).map(|i| rect(100 + i * 200, 100, 50, 50, true)));
        let input = set(rings);
        let cache = diagnostic_output_bounds(&input, &mut work()).unwrap();
        assert_eq!(cache.len(), 17);
        for hole in &input.regions[0].holes {
            let selected = diagnostic_clip_rings(&cache, hole, &mut work()).unwrap();
            assert_eq!(selected, vec![&input.regions[0].outer, hole]);
        }
        check(&input, &input, (vec![], vec![], vec![]));
    }
}
#[cfg(test)]
mod generated_pair_union_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;
    use clipper2_rust::{Path64, Paths64, Point64};

    fn work(bytes: u64) -> WorkBudget {
        WorkBudget::new(&ResourceBudget {
            memory_bytes: bytes,
            wall_time_seconds: 10,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }
    fn rectangle(x: i64, y: i64, width: i64, height: i64, clockwise: bool) -> Path64 {
        let mut path = vec![
            Point64::new(x, y),
            Point64::new(x + width, y),
            Point64::new(x + width, y + height),
            Point64::new(x, y + height),
        ];
        if clockwise {
            path.reverse();
        }
        path
    }
    fn checked(paths: Paths64) -> PolygonSet {
        let rings = paths
            .into_iter()
            .map(|path| Ring {
                points: path.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
            })
            .collect();
        PolygonSet::from_rings(
            rings,
            &AccuracyPolicy::default(),
            &mut work(64 * 1024 * 1024),
        )
        .unwrap()
    }
    fn twice_area(set: &PolygonSet) -> i128 {
        set.rings().map(|r| area2(&r.points).unwrap()).sum()
    }

    #[test]
    fn raw_opposite_windings_union_without_inventing_an_overlap_void() {
        let left = vec![rectangle(0, 0, 100_000, 100_000, true)];
        let right = vec![rectangle(50_000, 0, 100_000, 100_000, false)];
        let original = (left.clone(), right.clone());
        let joined = checked(
            PolygonSet::union_generated_pair_paths(
                &left,
                &right,
                &AccuracyPolicy::default(),
                &mut work(64 * 1024 * 1024),
            )
            .unwrap(),
        );
        assert_eq!((left.clone(), right.clone()), original);
        assert_eq!(joined.regions.len(), 1);
        assert!(joined.regions[0].holes.is_empty());
        assert_eq!(twice_area(&joined), 2 * 150_000_i128 * 100_000);
        let overlap = Point {
            x: 75_000,
            y: 50_000,
        };
        assert!(joined.contains_point(overlap));

        // Negative witness for the rejected merge: summing the independent
        // windings into one subject erases the otherwise occupied overlap.
        let flattened: Paths64 = left.into_iter().chain(right).collect();
        let cancelled = checked(
            PolygonSet::union_generated_paths(
                &flattened,
                &AccuracyPolicy::default(),
                &mut work(64 * 1024 * 1024),
            )
            .unwrap(),
        );
        assert_eq!(twice_area(&cancelled), 2 * 100_000_i128 * 100_000);
        assert!(!cancelled.contains_point(overlap));
    }

    #[test]
    fn raw_pair_keeps_owned_hole_and_independent_clockwise_island() {
        let left = vec![
            rectangle(0, 0, 1_000_000, 1_000_000, false),
            rectangle(200_000, 200_000, 600_000, 600_000, true),
        ];
        let right = vec![rectangle(400_000, 400_000, 200_000, 200_000, true)];
        let joined = checked(
            PolygonSet::union_generated_pair_paths(
                &left,
                &right,
                &AccuracyPolicy::default(),
                &mut work(64 * 1024 * 1024),
            )
            .unwrap(),
        );
        assert_eq!(joined.regions.len(), 2);
        assert_eq!(
            joined.regions.iter().map(|r| r.holes.len()).sum::<usize>(),
            1
        );
        assert_eq!(twice_area(&joined), 2 * 680_000_000_000_i128);
        assert!(joined.contains_point(Point {
            x: 100_000,
            y: 100_000
        }));
        assert!(!joined.contains_point(Point {
            x: 300_000,
            y: 300_000
        }));
        assert!(joined.contains_point(Point {
            x: 500_000,
            y: 500_000
        }));
    }

    #[test]
    fn raw_pair_bounds_degenerate_inputs_and_returns_no_partial_result_on_refusal() {
        let left = vec![vec![Point64::new(-10, -10), Point64::new(-5, -5)], vec![]];
        let right = vec![rectangle(0, 0, 100_000, 100_000, false)];
        let policy = AccuracyPolicy::default();
        let joined = checked(
            PolygonSet::union_generated_pair_paths(
                &left,
                &right,
                &policy,
                &mut work(64 * 1024 * 1024),
            )
            .unwrap(),
        );
        assert_eq!(joined.regions.len(), 1);
        assert_eq!(twice_area(&joined), 2 * 100_000_i128 * 100_000);
        let mut cancelled = work(64 * 1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            PolygonSet::union_generated_pair_paths(&left, &right, &policy, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        let outside = vec![vec![Point64::new(1_000_000_001, 0)]];
        assert_eq!(
            PolygonSet::union_generated_pair_paths(
                &outside,
                &right,
                &policy,
                &mut work(64 * 1024 * 1024),
            )
            .unwrap_err()
            .code,
            "coordinate_range"
        );
    }
}

#[cfg(test)]
mod reservation_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;
    use std::f64::consts::PI;

    fn work(bytes: u64) -> WorkBudget {
        WorkBudget::new(&ResourceBudget {
            memory_bytes: bytes,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }

    #[test]
    fn reservation_index_dies_before_backend_and_union_retains_exact_output() {
        use clipper2_rust::{FillRule, Point64};
        let paths = vec![
            [(0, 0), (100, 0), (100, 100), (0, 100)]
                .map(|(x, y)| Point64::new(x, y))
                .to_vec(),
        ];
        let policy = AccuracyPolicy::default();
        // Four structural corners, no nonadjacent contact. The candidate
        // index and backend arenas occupy successive, not overlapping, phases.
        let backend = backend_bytes(4, 0).unwrap();
        let mut exact = work(backend);
        PolygonSet::reserve_union_paths(&paths, &policy, &mut exact).unwrap();

        let input_bytes = paths_capacity_bytes(&paths).unwrap();
        let peak = input_bytes + backend + 256; // Actual execution meter.
        let mut budget = work(peak);
        let output = PolygonSet::union_generated_paths(&paths, &policy, &mut budget).unwrap();
        assert_eq!(
            output,
            clipper2_rust::union_subjects_64(&paths, FillRule::NonZero)
        );
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].len(), 4);
        let twice_area: i128 = (0..4)
            .map(|i| {
                let (a, b) = (output[0][i], output[0][(i + 1) % 4]);
                i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x)
            })
            .sum();
        assert_eq!(twice_area, 20_000);
        assert_eq!(output[0].len(), 4);
    }

    #[test]
    fn reservation_index_propagates_cancellation_raised_during_insertion() {
        let candidates = [0, 100].map(|x| EdgeCandidate {
            bounds: edge_envelope(Point { x, y: 0 }, Point { x, y: 10 }, 4).unwrap(),
            segment: None,
            vertices: None,
        });
        // Trigger the real cancellation flag after the first index insertion,
        // while scratch is live. It must propagate, without a backend call.
        let mut cancelled = work(1024 * 1024);
        let flag = cancelled.cancellation_handle();
        let boxes = candidates.into_iter().enumerate().map(|(i, candidate)| {
            if i == 1 {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(candidate)
        });
        assert_eq!(
            reserve_envelopes(2, boxes, 4, 1, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        assert_eq!(cancelled.checkpoint().unwrap_err().code, "cancelled");
    }

    #[test]
    fn backend_typed_vec_growth_has_one_exclusive_transient_allocation() {
        use clipper2_rust::engine::{
            Active, HorzJoin, HorzSegment, IntersectNode, LocalMinima, OutPt, OutRec, PathType,
            Vertex,
        };
        use std::mem::size_of;

        // These are capacity witnesses for the audited std allocation rules,
        // not measurements of allocator RSS or a replacement for the source
        // proof. Exercise both push growth and reserve after clear/reuse.
        fn check<T>(make: impl Fn(usize) -> T) {
            assert!((2..=1024).contains(&size_of::<T>()));
            for initial in [0, 3, 5, 17, 257] {
                let mut arena = Vec::with_capacity(initial);
                assert_eq!(arena.capacity(), initial);
                let mut requested = initial;
                for count in [1, 3, 4, 5, 8, 9, 16, 17, 257, 513, 1025] {
                    arena.clear();
                    let old = arena.capacity();
                    arena.reserve(count);
                    requested = requested.max(count);
                    if arena.capacity() != old {
                        assert!(old + arena.capacity() <= 3 * (requested + 4));
                    }
                    assert!(arena.capacity() <= 2 * (requested + 4));
                    for i in 0..=count {
                        let old = arena.capacity();
                        requested = requested.max(arena.len() + 1);
                        arena.push(make(i));
                        if arena.capacity() != old {
                            assert!(old + arena.capacity() <= 3 * (requested + 4));
                        }
                        assert!(arena.capacity() <= 2 * (requested + 4));
                    }
                }
            }
        }
        let point = |i| clipper2_rust::Point64::new(i as i64, 0);
        check(|i| Vertex::new(point(i)));
        check(|_| Active::new());
        check(|i| OutPt::new(point(i), i));
        check(OutRec::new);
        check(|i| LocalMinima::new(i, PathType::Subject, false));
        check(|_| HorzSegment::new());
        check(|_| HorzJoin::new());
        check(|i| IntersectNode::with_edges(i, i, point(i)));
        check(point);
        check(|_| clipper2_rust::Path64::new());
        check(|i| i);
        check(|i| i as i64);

        // Std's minimum sort scratch is 48 elements. For every backend type
        // actually sorted it fits the 4096-byte stack buffer, so a heap scratch
        // request never exceeds the sorted length, including short inputs.
        for width in [
            size_of::<LocalMinima>(),
            size_of::<IntersectNode>(),
            size_of::<HorzSegment>(),
        ] {
            assert!(48 * width <= 4096);
        }
    }

    #[test]
    fn push_only_arena_peaks_cover_actual_growth_clear_and_sort_storage() {
        use clipper2_rust::engine::{
            Active, HorzJoin, HorzSegment, IntersectNode, LocalMinima, OutPt, OutRec, PathType,
            Vertex,
        };
        fn check<T>(make: impl Fn(usize) -> T, sorted: bool) {
            let width = std::mem::size_of::<T>() as u64;
            for maximum in [0, 1, 3, 4, 5, 7, 8, 9, 16, 17, 63, 65, 257, 1025] {
                let (resident, transient) = push_arena_bytes::<T>(maximum, sorted).unwrap();
                let mut v = Vec::new();
                for _ in 0..2 {
                    v.clear();
                    for i in 0..maximum as usize {
                        let old = v.capacity() as u64 * width;
                        v.push(make(i));
                        let current = v.capacity() as u64 * width;
                        assert!(current <= resident);
                        if old != current {
                            // A moving allocator can hold both buffers. This
                            // checks the modeled transient without claiming RSS.
                            assert!(old <= transient);
                            assert!(old + current <= resident + transient);
                        }
                    }
                    if sorted {
                        // Std's source-audited heap scratch has <=len entries;
                        // its minimum 48 entries fit on the stack for these T.
                        assert!(48 * width <= 4096);
                        assert!(maximum * width <= transient);
                    }
                }
            }
        }
        let point = |i| clipper2_rust::Point64::new(i as i64, 0);
        check(|i| Vertex::new(point(i)), false);
        check(|_| Active::new(), false);
        check(|i| LocalMinima::new(i, PathType::Subject, false), true);
        check(|i| i as i64, false);
        check(|i| OutPt::new(point(i), i), false);
        check(OutRec::new, false);
        check(|_| HorzSegment::new(), true);
        check(|i| IntersectNode::with_edges(i, i, point(i)), true);
        check(|_| HorzJoin::new(), false);
        assert_eq!(
            push_arena_bytes::<u64>(u64::MAX, false).unwrap_err().code,
            "resource_budget"
        );
        assert_eq!(
            push_arena_bytes::<[u8; 86]>(32, true).unwrap_err().code,
            "polygon_backend"
        );
    }

    #[test]
    fn wave31_recorded_union_demand_fits_original_available_bytes() {
        use clipper2_rust::engine::{
            Active, ClipperBase, HorzJoin, HorzSegment, IntersectNode, LocalMinima, OutPt, OutRec,
            Vertex,
        };
        use std::mem::size_of;
        // Scalar replay of the recorded refusal, NOT a grille geometry run.
        // Keep exact n/k: no contact exclusion, vertex compaction or new limit.
        let n = 635_626;
        let k = 151_522;
        let incidence = n + 2 * k;
        let point = size_of::<clipper2_rust::Point64>() as u64;
        let path = size_of::<clipper2_rust::Path64>() as u64;
        let old_input = (size_of::<Vertex>()
            + 2 * size_of::<Active>()
            + size_of::<LocalMinima>()
            + size_of::<usize>()
            + 2 * size_of::<i64>()) as u64
            + 6 * point
            + 3 * path;
        let old_output = 8 * size_of::<OutPt>() as u64
            + 4 * size_of::<OutRec>() as u64
            + 2 * size_of::<HorzSegment>() as u64
            + 8 * point
            + 4 * path;
        let old_contacts = (size_of::<IntersectNode>() + size_of::<HorzJoin>()) as u64;
        let old = 3 * ((n + 4) * old_input + (incidence + 4) * old_output + (k + 4) * old_contacts)
            + size_of::<ClipperBase>() as u64;
        let peak = backend_bytes(n, k).unwrap();
        assert!(peak < old);
        if cfg!(target_pointer_width = "64") {
            assert_eq!(old, 5_484_090_984, "recorded backend layout changed");
            assert!(
                peak + 256 <= 4_194_348_136,
                "new peak {peak} still exceeds unchanged wave31 remaining bytes"
            );
        }
    }

    #[test]
    fn refined_joint_union_peak_keeps_every_analytic_grid_aperture() {
        use clipper2_rust::{ClipType, FillRule, Paths64, Point64};
        let rectangle = |x, y, w, h| {
            [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
                .map(|(x, y)| Point64::new(x, y))
                .to_vec()
        };
        let left: Paths64 = (0..8).map(|i| rectangle(30 * i, 0, 10, 220)).collect();
        let right: Paths64 = (0..8).map(|i| rectangle(0, 30 * i, 220, 10)).collect();
        let original = (left.clone(), right.clone());
        let policy = AccuracyPolicy::default();
        let demand = PolygonSet::actual_path_demand(
            left.iter().chain(right.iter()),
            &policy,
            &mut work(64 * 1024 * 1024),
            false,
        )
        .unwrap();
        let input_bytes =
            paths_capacity_bytes(&left).unwrap() + paths_capacity_bytes(&right).unwrap();
        let mut budget = work(input_bytes + demand.bytes + 256);
        budget.charge(input_bytes, 0).unwrap();
        let output =
            PolygonSet::union_generated_pair_paths(&left, &right, &policy, &mut budget).unwrap();
        assert_eq!((&left, &right), (&original.0, &original.1));
        assert_eq!(
            output,
            clipper2_rust::boolean_op_64(ClipType::Union, FillRule::NonZero, &left, &right)
        );
        let polygons = PolygonSet::from_rings(
            output
                .into_iter()
                .map(|path| Ring {
                    points: path.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
                })
                .collect(),
            &policy,
            &mut work(64 * 1024 * 1024),
        )
        .unwrap();
        assert_eq!(polygons.regions.len(), 1);
        assert_eq!(polygons.regions[0].holes.len(), 49);
        let twice_area: i128 = polygons.rings().map(|r| area2(&r.points).unwrap()).sum();
        assert_eq!(twice_area, 2 * (220 * 220 - 49 * 20 * 20));
        // Independent analytic set membership through every bar and every
        // aperture, including their four corner quadrants; no area-only gate.
        for x in (5..220).step_by(10) {
            for y in (5..220).step_by(10) {
                assert_eq!(
                    polygons.contains_point(Point { x, y }),
                    x % 30 < 10 || y % 30 < 10,
                    "lost bar/aperture at {x},{y}"
                );
            }
        }
    }

    #[test]
    fn backend_nested_paths_move_headers_without_cloning_retained_points() {
        use clipper2_rust::{Path64, Paths64, Point64};
        let mut paths = Paths64::new();
        let mut total_points = 0;
        for len in [2, 3, 5, 9, 17, 33, 65, 129, 257, 513] {
            let mut path = Path64::new();
            for i in 0..len {
                path.push(Point64::new(i as i64, len as i64));
            }
            let pointers: Vec<_> = paths.iter().map(|p| p.as_ptr()).collect();
            let old_headers = paths.capacity();
            total_points += len;
            paths.push(path);
            for (old, retained) in pointers.into_iter().zip(&paths) {
                assert_eq!(old, retained.as_ptr());
            }
            if paths.capacity() != old_headers {
                assert!(old_headers + paths.capacity() <= 3 * (paths.len() + 4));
            }
            assert!(paths.iter().map(Vec::capacity).sum::<usize>() <= 2 * total_points);
        }
        // add_path clones the used input points, not spare input capacity;
        // its vertex-index collect also has an exact TrustedLen allocation.
        let mut oversized = Path64::with_capacity(4096);
        oversized.extend_from_slice(&paths[1]);
        let copied = oversized.clone();
        assert_eq!(copied, paths[1]);
        assert_eq!(copied.capacity(), copied.len());
        let indices: Vec<usize> = (123..123 + copied.len()).collect();
        assert_eq!(indices.capacity(), indices.len());
    }

    #[test]
    fn crossing_unions_keep_exact_output_near_the_live_storage_limit() {
        use clipper2_rust::{FillRule, Paths64, Point64};
        // Each separated pair has eight input edges and four proper crossings.
        // Its union is a 12-vertex cross of area 300*100 + 100*300 - 100*100.
        // No endpoint/contact can be omitted to make this memory case fit.
        let count = 70;
        let mut paths = Paths64::with_capacity(2 * count);
        for i in 0..count {
            let x = i as i64 * 1000;
            for corners in [
                [(x, 0), (x + 300, 0), (x + 300, 100), (x, 100)],
                [
                    (x + 100, -100),
                    (x + 200, -100),
                    (x + 200, 200),
                    (x + 100, 200),
                ],
            ] {
                paths.push(corners.map(|(x, y)| Point64::new(x, y)).to_vec());
            }
        }
        let policy = AccuracyPolicy::default();
        let input_bytes = paths_capacity_bytes(&paths).unwrap();
        let mut budget = work(6 * 1024 * 1024);
        budget.charge(input_bytes, 0).unwrap();
        let output = PolygonSet::union_generated_paths(&paths, &policy, &mut budget).unwrap();
        assert_eq!(output.len(), count);
        assert!(output.iter().all(|p| p.len() == 12));
        let twice_area: i128 = output
            .iter()
            .map(|path| {
                (0..path.len())
                    .map(|i| {
                        let a = path[i];
                        let b = path[(i + 1) % path.len()];
                        i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x)
                    })
                    .sum::<i128>()
            })
            .sum();
        assert_eq!(twice_area, 2 * count as i128 * 50_000);
        // The ordinary pinned entrypoint supplies exact output parity; the
        // independent area above prevents matching two equally wrong outputs
        // from being the only success oracle.
        assert_eq!(
            output,
            clipper2_rust::union_subjects_64(&paths, FillRule::NonZero)
        );

    }
    #[test]
    fn separated_squares_union_uses_active_work_not_all_input_pairs() {
        let count = 4096_i64;
        let side = 100_i64;
        let paths = (0..count)
            .map(|i| {
                let base = 1000 * i;
                [
                    (base, base),
                    (base + side, base),
                    (base + side, base + side),
                    (base, base + side),
                ]
                .map(|(x, y)| clipper2_rust::Point64::new(x, y))
                .to_vec()
            })
            .collect::<Vec<_>>();
        // 16,384 input edges would demand 268,435,456 units under n*n. The
        // fixed 16M allowance must now cover the actual metered backend work.
        // It is not an increased default or a new static complexity estimate.
        let resources = ResourceBudget {
            memory_bytes: 256 * 1024 * 1024,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        };
        let mut budget = WorkBudget::with_work_limit(&resources, 16_000_000).unwrap();
        let output =
            PolygonSet::union_generated_paths(&paths, &AccuracyPolicy::default(), &mut budget)
                .unwrap();
        assert_eq!(
            output.len(),
            count as usize,
            "every separated square must survive"
        );
        let twice_area: i128 = output
            .iter()
            .map(|path| {
                let points = path
                    .iter()
                    .map(|p| Point { x: p.x, y: p.y })
                    .collect::<Vec<_>>();
                area2(&points).unwrap()
            })
            .sum();
        assert_eq!(twice_area, 2 * i128::from(count) * i128::from(side).pow(2));

    }

    #[test]
    fn structural_join_exclusion_requires_input_identity_and_nonfolded_rays() {
        let edge = |points: [(i64, i64); 2], vertices| {
            let [a, b] = points.map(|(x, y)| Point { x, y });
            EdgeCandidate {
                bounds: edge_envelope(a, b, 2).unwrap(),
                segment: Some([a, b]),
                vertices: Some(vertices),
            }
        };
        let first = edge([(-100, 0), (0, 0)], [0, 1]);
        for (last, expected) in [
            ((100, 0), true),
            ((0, 100), true),
            ((0, -100), true),
            ((100, 100), true),
            ((-100, 1), false), // near fold remains a rounding candidate
            ((-100, 0), false), // positive-length overlap
            ((0, 0), false),    // degenerate edge
        ] {
            let second = edge([(0, 0), last], [1, 2]);
            assert_eq!(ordinary_structural_join(&first, &second), expected);
            assert_eq!(ordinary_structural_join(&second, &first), expected);
        }
        let separate_path = edge([(0, 0), (0, 100)], [3, 4]);
        assert!(!ordinary_structural_join(&first, &separate_path));
        assert!(possible_rounded_contact(
            first.segment.unwrap(),
            separate_path.segment.unwrap()
        ));
        let mut unknown_offset = edge([(0, 0), (100, 0)], [1, 2]);
        unknown_offset.vertices = None;
        assert!(!ordinary_structural_join(&first, &unknown_offset));
    }

    #[test]
    fn acute_structural_join_excludes_only_minima_and_monotone_vertices() {
        let edge = |a, b, vertices| EdgeCandidate {
            bounds: edge_envelope(a, b, 2).unwrap(),
            segment: Some([a, b]),
            vertices: Some(vertices),
        };
        let reverse = |mut e: EdgeCandidate| {
            e.segment.as_mut().unwrap().swap(0, 1);
            e.vertices.as_mut().unwrap().swap(0, 1);
            e
        };
        // Each pair has positive dot product at p unless an edge is zero.
        // Expectations distinguish scanline topology, not an angle threshold.
        for (u, v, expected, label) in [
            ((-100, -1), (-100, -2), true, "strict minimum"),
            ((-100, -1), (-100, 1), true, "strict monotone"),
            ((-100, 1), (-100, 2), false, "strict maximum"),
            ((-100, 0), (-100, -1), false, "horizontal minimum"),
            ((-100, 0), (-100, 1), false, "horizontal maximum"),
            ((-100, -1), (-200, -2), false, "collinear overlap"),
            ((-100, -1), (-100, -1), false, "retraced edge"),
            ((-100, -1), (0, 0), false, "zero edge"),
        ] {
            for (tx, ty) in [(0, 0), (999_000_000, -999_000_000)] {
                let p = Point { x: tx, y: ty };
                let u = Point {
                    x: tx + u.0,
                    y: ty + u.1,
                };
                let v = Point {
                    x: tx + v.0,
                    y: ty + v.1,
                };
                let first = edge(u, p, [0, 1]);
                let second = edge(p, v, [1, 2]);
                for a in [first, reverse(first)] {
                    for b in [second, reverse(second)] {
                        assert_eq!(ordinary_structural_join(&a, &b), expected, "{label}");
                        assert_eq!(ordinary_structural_join(&b, &a), expected, "{label}");
                    }
                }
            }
        }
        let p = Point { x: 0, y: 0 };
        let first = edge(Point { x: -100, y: -1 }, p, [0, 1]);
        let second = edge(p, Point { x: -100, y: -2 }, [1, 2]);
        for vertices in [[3, 4], [8, 9]] {
            // Coordinate coincidence alone cannot prove adjacency, whether
            // these IDs belong to another path or a nonadjacent part of one.
            let separate = EdgeCandidate {
                vertices: Some(vertices),
                ..second
            };
            assert!(!ordinary_structural_join(&first, &separate));
            assert!(possible_rounded_contact(
                first.segment.unwrap(),
                separate.segment.unwrap()
            ));
        }
        let wrong_coordinate = edge(Point { x: 0, y: -1 }, Point { x: -100, y: -2 }, [1, 2]);
        assert!(!ordinary_structural_join(&first, &wrong_coordinate));
        assert!(possible_rounded_contact(
            first.segment.unwrap(),
            wrong_coordinate.segment.unwrap()
        ));
    }

    #[test]
    fn one_tick_triangle_union_matches_pinned_collapse_without_preservation_claim() {
        // 64 separated triangles, each with vertical base 1 and altitude 100:
        // total area = 64 * 1 * 100 / 2 = 3,200 square integer ticks.
        // Pinned engine_fns::{pts_really_close,is_very_small_triangle} removes
        // triangles having ANY pair with |dx|<2 AND |dy|<2. The one-tick base
        // triggers that rule despite the nonzero area. This records backend
        // collapse behavior only; it is not evidence of feature preservation.
        let count = 64_i64;
        let paths: clipper2_rust::Paths64 = (0..count)
            .map(|i| {
                let x = i * 1000;
                [(x, 0), (x - 100, -1), (x - 100, -2)]
                    .map(|(x, y)| clipper2_rust::Point64::new(x, y))
                    .to_vec()
            })
            .collect();
        let twice_input_area: i128 = paths
            .iter()
            .map(|path| {
                (0..path.len())
                    .map(|i| {
                        let a = path[i];
                        let b = path[(i + 1) % path.len()];
                        i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y)
                    })
                    .sum::<i128>()
            })
            .sum();
        assert_eq!(twice_input_area, 6400);
        let mut budget = work(3 * 1024 * 1024);
        let output =
            PolygonSet::union_generated_paths(&paths, &AccuracyPolicy::default(), &mut budget)
                .unwrap();
        assert!(
            output.is_empty(),
            "pinned cleanup removes the one-tick bases"
        );
    }

    #[test]
    fn acute_triangle_union_reserves_minimum_once_and_keeps_exact_area() {
        // A 10x similar copy lies outside the pinned two-tick proximity rule:
        // base 10, altitude 1000, area = 64 * 10 * 1000 / 2 = 320,000 ticks².
        // Each has an acute minimum at its tip AND an acute maximum at its
        // opposite endpoint. The maximum remains a reserved contact. Scaling
        // retains n=192 input edges and k=64 contacts; separated paths stay
        // outside the four-tick contact neighborhood. The allocation formula
        // therefore has the same contact bound, with the same 3MiB budget.
        // Counting the minima again gave k=128 and exceeded that allowance
        // under the former four-copy allocation model.
        let count = 64_i64;
        let scale = 10_i64;
        let paths: clipper2_rust::Paths64 = (0..count)
            .map(|i| {
                let x = i * 1000 * scale;
                [
                    (x, 0),
                    (x - 100 * scale, -scale),
                    (x - 100 * scale, -2 * scale),
                ]
                .map(|(x, y)| clipper2_rust::Point64::new(x, y))
                .to_vec()
            })
            .collect();
        let mut budget = work(3 * 1024 * 1024);
        let output =
            PolygonSet::union_generated_paths(&paths, &AccuracyPolicy::default(), &mut budget)
                .unwrap();
        assert_eq!(output.len(), count as usize);
        let mut twice_area = 0_i128;
        let mut tips = Vec::new();
        for path in &output {
            assert_eq!(path.len(), 3, "each isolated triangle must remain complete");
            for i in 0..path.len() {
                let a = path[i];
                let b = path[(i + 1) % path.len()];
                twice_area += i128::from(a.x) * i128::from(b.y) - i128::from(b.x) * i128::from(a.y);
            }
            let mut points: Vec<_> = path.iter().map(|p| (p.x, p.y)).collect();
            points.sort_unstable();
            let x = points[2].0;
            assert_eq!(
                points,
                [
                    (x - 100 * scale, -2 * scale),
                    (x - 100 * scale, -scale),
                    (x, 0)
                ]
            );
            tips.push(x);
        }
        tips.sort_unstable();
        assert_eq!(
            tips,
            (0..count).map(|i| i * 1000 * scale).collect::<Vec<_>>()
        );
        assert_eq!(twice_area, 640_000);
    }

    #[test]
    fn detailed_square_union_reserves_existing_vertices_once() {
        // 8,192 real input vertices, with 8,192 ordinary joins and no new
        // intersections. Counting each join as two additional split incidences
        // exceeded 128MiB before entering Clipper despite this simple output.
        let per_side = 2048_i64;
        let step = 100_i64;
        let side = per_side * step;
        let mut path = Vec::new();
        for i in 0..per_side {
            path.push(clipper2_rust::Point64::new(i * step, 0));
        }
        for i in 0..per_side {
            path.push(clipper2_rust::Point64::new(side, i * step));
        }
        for i in 0..per_side {
            path.push(clipper2_rust::Point64::new(side - i * step, side));
        }
        for i in 0..per_side {
            path.push(clipper2_rust::Point64::new(0, side - i * step));
        }
        let paths = vec![path];
        let mut budget = work(128 * 1024 * 1024);
        PolygonSet::reserve_union_paths(&paths, &AccuracyPolicy::default(), &mut budget).unwrap();
        let output = clipper2_rust::union_subjects_64(&paths, clipper2_rust::FillRule::NonZero);
        budget.checkpoint().unwrap();
        assert_eq!(output.len(), 1);
        let points: Vec<_> = output[0].iter().map(|p| Point { x: p.x, y: p.y }).collect();
        assert_eq!(area2(&points).unwrap(), 2 * i128::from(side).pow(2));
        assert!(points.iter().all(|p| {
            (0..=side).contains(&p.x)
                && (0..=side).contains(&p.y)
                && (p.x == 0 || p.x == side || p.y == 0 || p.y == side)
        }));
    }

    #[test]
    fn exact_contact_filter_keeps_crossings_and_four_tick_rounding_neighborhood() {
        let cases = [
            ([(0, 0), (100, 100)], [(0, 100), (100, 0)], true),
            ([(0, 0), (100, 100)], [(100, 100), (0, 0)], true),
            ([(0, 0), (100, 0)], [(0, 4), (100, 4)], true),
            ([(0, 0), (100, 0)], [(0, 5), (100, 5)], false),
            ([(0, 0), (10, 0)], [(14, 4), (20, 4)], true),
            ([(0, 0), (10, 0)], [(15, 4), (20, 4)], false),
            // Parallel diagonals y=x and y=x+8 are exactly four ticks apart
            // in L-infinity, even though their vertical separation is eight.
            ([(0, 0), (100, 100)], [(0, 8), (92, 100)], true),
            ([(0, 0), (100, 100)], [(0, 9), (91, 100)], false),
            // The AABBs overlap, but the finite oblique segments stay far apart.
            ([(0, 0), (100, 100)], [(0, 100), (40, 60)], false),
            (
                [
                    (-1_000_000_000, -1_000_000_000),
                    (1_000_000_000, 1_000_000_000),
                ],
                [(-1_000_000_000, -999_999_992), (999_999_992, 1_000_000_000)],
                true,
            ),
            (
                [
                    (-1_000_000_000, -1_000_000_000),
                    (1_000_000_000, 1_000_000_000),
                ],
                [(-1_000_000_000, -999_999_991), (999_999_991, 1_000_000_000)],
                false,
            ),
        ];
        for (first, second, expected) in cases {
            for swap_axes in [false, true] {
                for sign in [-1, 1] {
                    let point = |(x, y)| {
                        if swap_axes {
                            Point { x: sign * y, y: x }
                        } else {
                            Point { x: sign * x, y }
                        }
                    };
                    let a = first.map(point);
                    let b = second.map(point);
                    for (a, b) in [(a, b), (b, a), ([a[1], a[0]], b), (a, [b[1], b[0]])] {
                        assert_eq!(possible_rounded_contact(a, b), expected, "{a:?}, {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn oblique_disjoint_strips_union_within_budget_despite_overlapping_aabbs() {
        let policy = AccuracyPolicy::default();
        let paths: Vec<_> = (0..128_i64)
            .map(|i| {
                let v = i * 50_000;
                let width = 12_500;
                let length = 10_000_000;
                // Basis (1,1),(-1,1) has determinant two: area per strip is
                // 2*100*.125 = 25mm². Parallel strips have a .375mm basis gap.
                [
                    (-v, v),
                    (length - v, length + v),
                    (length - v - width, length + v + width),
                    (-v - width, v + width),
                ]
                .map(|(x, y)| clipper2_rust::Point64::new(x, y))
                .to_vec()
            })
            .collect();
        let mut budget = work(64 * 1024 * 1024);
        PolygonSet::reserve_union_paths(&paths, &policy, &mut budget).unwrap();
        let output = clipper2_rust::union_subjects_64(&paths, clipper2_rust::FillRule::NonZero);
        budget.checkpoint().unwrap();
        assert_eq!(
            output.len(),
            128,
            "no strip may be lost or joined across the gap"
        );
        let rings = output
            .into_iter()
            .map(|p| Ring {
                points: p.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
            })
            .collect::<Vec<_>>();
        let twice_area: i128 = rings.iter().map(|r| area2(&r.points).unwrap()).sum();
        assert_eq!(twice_area, 64_000_000_000_000);
        let result = PolygonSet::from_rings(rings, &policy, &mut budget).unwrap();
        assert_eq!(result.regions.len(), 128);
        assert!(result.regions.iter().all(|r| r.holes.is_empty()));
    }

    // Exact rational clipping of a segment against a union of integer boxes.
    // Endpoint-only or sampled checks could miss a gap between two envelopes.
    fn covers_segment(boxes: &[EdgeEnvelope], a: Point, b: Point) -> bool {
        type Fraction = (i128, i128); // positive denominator
        fn compare(a: Fraction, b: Fraction) -> std::cmp::Ordering {
            (a.0 * b.1).cmp(&(b.0 * a.1))
        }
        let mut intervals = Vec::new();
        'next_box: for bounds in boxes {
            let (mut lo, mut hi) = ((0, 1), (1, 1));
            for (start, end, low, high) in [
                (a.x, b.x, bounds.min_x, bounds.max_x),
                (a.y, b.y, bounds.min_y, bounds.max_y),
            ] {
                let d = i128::from(end) - i128::from(start);
                if d == 0 {
                    if start < low || start > high {
                        continue 'next_box;
                    }
                    continue;
                }
                let (enter, leave) = if d > 0 {
                    (
                        (i128::from(low) - i128::from(start), d),
                        (i128::from(high) - i128::from(start), d),
                    )
                } else {
                    (
                        (i128::from(start) - i128::from(high), -d),
                        (i128::from(start) - i128::from(low), -d),
                    )
                };
                if compare(enter, lo).is_gt() {
                    lo = enter;
                }
                if compare(leave, hi).is_lt() {
                    hi = leave;
                }
                if compare(lo, hi).is_gt() {
                    continue 'next_box;
                }
            }
            intervals.push((lo, hi));
        }
        intervals.sort_by(|a, b| compare(a.0, b.0));
        let mut end = (0, 1);
        for (lo, hi) in intervals {
            if compare(lo, end).is_gt() {
                return false;
            }
            if compare(hi, end).is_gt() {
                end = hi;
            }
            if compare(end, (1, 1)).is_ge() {
                return true;
            }
        }
        false
    }

    #[test]
    fn envelope_edge_coverage_detects_interior_gaps() {
        let a = Point { x: 0, y: 0 };
        let b = Point { x: 10, y: 10 };
        let left = EdgeEnvelope {
            min_x: 0,
            max_x: 4,
            min_y: 0,
            max_y: 4,
        };
        let right = EdgeEnvelope {
            min_x: 6,
            max_x: 10,
            min_y: 6,
            max_y: 10,
        };
        assert!(!covers_segment(&[left, right], a, b));
        let bridge = EdgeEnvelope {
            min_x: 4,
            max_x: 6,
            min_y: 4,
            max_y: 6,
        };
        assert!(covers_segment(&[right, left, bridge], a, b));
        assert!(covers_segment(&[right, left, bridge], b, a));
        assert!(!covers_segment(
            &[left],
            Point { x: -1, y: 2 },
            Point { x: 5, y: 2 }
        ));
    }

    #[test]
    fn pinned_offset_output_edges_stay_inside_reserved_join_envelopes() {
        let policy = AccuracyPolicy::default();
        let q = Quantizer::new(&policy).unwrap();
        let shapes: &[(&str, &[[f64; 2]])] = &[
            ("acute", &[[0., 0.], [20., 0.], [1., 2.]]),
            (
                "obtuse",
                &[[0., 0.], [12., 0.], [15., 6.], [8., 12.], [-2., 7.]],
            ),
            (
                "concave",
                &[
                    [0., 0.],
                    [12., 0.],
                    [12., 12.],
                    [8., 12.],
                    [6., 4.],
                    [4., 12.],
                    [0., 12.],
                ],
            ),
            (
                "near_straight",
                &[[0., 0.], [12., 0.], [12., 8.], [6., 8.01], [0., 8.]],
            ),
        ];
        for &(name, vertices) in shapes {
            for angle in [0_f64, 0.371] {
                let rotate = |p: [f64; 2]| {
                    q.point([
                        p[0] * angle.cos() - p[1] * angle.sin(),
                        p[0] * angle.sin() + p[1] * angle.cos(),
                    ])
                    .unwrap()
                };
                let outer = Ring {
                    points: vertices.iter().copied().map(rotate).collect(),
                };
                // Repeat with the same shape as a clockwise cavity, ensuring
                // both material orientations share the same enclosure argument.
                let enclosing = Ring {
                    points: [[-5., -5.], [25., -5.], [25., 20.], [-5., 20.]]
                        .map(rotate)
                        .to_vec(),
                };
                for cavity in [false, true] {
                    let mut rings = vec![outer.clone()];
                    if cavity {
                        rings[0].points.reverse();
                        rings.insert(0, enclosing.clone());
                    }
                    let polygons =
                        PolygonSet::from_rings(rings, &policy, &mut work(128 * 1024 * 1024))
                            .unwrap();
                    for delta_mm in [-0.25_f64, 0.25] {
                        let delta = q.tick(delta_mm).unwrap();
                        for (join, limit) in [
                            (clipper2_rust::JoinType::Square, 2_f64),
                            (clipper2_rust::JoinType::Miter, 2.),
                            (clipper2_rust::JoinType::Miter, 100.),
                        ] {
                            let expansion = (delta.unsigned_abs() as f64 * limit).ceil() as i64;
                            let mut boxes = Vec::new();
                            for ring in polygons.rings() {
                                for i in 0..ring.points.len() {
                                    let a =
                                        offset_join_envelope(ring, i, delta, expansion).unwrap();
                                    let b = offset_join_envelope(
                                        ring,
                                        (i + 1) % ring.points.len(),
                                        delta,
                                        expansion,
                                    )
                                    .unwrap();
                                    boxes.push(EdgeEnvelope {
                                        min_x: a.min_x.min(b.min_x),
                                        max_x: a.max_x.max(b.max_x),
                                        min_y: a.min_y.min(b.min_y),
                                        max_y: a.max_y.max(b.max_y),
                                    });
                                }
                            }
                            let mut budget = work(128 * 1024 * 1024);
                            reserve_offset(&polygons, delta, expansion, &mut budget).unwrap();
                            let output = clipper2_rust::inflate_paths_64(
                                &polygons.paths(),
                                delta as f64,
                                join,
                                clipper2_rust::EndType::Polygon,
                                limit,
                                0.,
                            );
                            budget.checkpoint().unwrap();
                            assert!(
                                !output.is_empty(),
                                "{name}, angle={angle}, cavity={cavity}, delta={delta_mm}, {join:?}/{limit}"
                            );
                            for path in &output {
                                for (a, b) in path.iter().zip(path.iter().cycle().skip(1)) {
                                    let a = Point { x: a.x, y: a.y };
                                    let b = Point { x: b.x, y: b.y };
                                    assert!(
                                        covers_segment(&boxes, a, b),
                                        "Unreserved offset edge {a:?}->{b:?}: {name}, angle={angle}, cavity={cavity}, delta={delta_mm}, {join:?}/{limit}"
                                    );
                                }
                            }
                            let shifted = Point {
                                x: q.tick(100.).unwrap(),
                                y: q.tick(100.).unwrap(),
                            };
                            assert!(!covers_segment(&boxes, shifted, shifted));
                        }
                    }
                }
            }
        }
    }

    // Explicit convex capsules, not a call into the offset implementation. Each
    // 8mm segment has radius .5mm and two 16-segment semicircles. Shared capsules
    // are ordinary software geometry, with no measured bead-shape claim.
    fn capsule(start: f64) -> clipper2_rust::Path64 {
        let q = Quantizer::new(&AccuracyPolicy::default()).unwrap();
        let mut path = Vec::new();
        for (center, begin) in [(start + 8., -PI / 2.), (start, PI / 2.)] {
            for step in 0..=16 {
                let angle = begin + PI * step as f64 / 16.;
                let p = q
                    .point([center + 0.5 * angle.cos(), 0.5 * angle.sin()])
                    .unwrap();
                path.push(clipper2_rust::Point64::new(p.x, p.y));
            }
        }
        path
    }

    #[test]
    fn actual_capsule_edges_allow_overlapping_sweep_with_bounded_reservation() {
        let policy = AccuracyPolicy::default();
        let paths: Vec<_> = (0..32).map(|i| capsule(4. * i as f64)).collect();
        let mut budget = work(128 * 1024 * 1024);
        PolygonSet::reserve_union_paths(&paths, &policy, &mut budget).unwrap();
        let union = clipper2_rust::union_64(&paths, &vec![], clipper2_rust::FillRule::NonZero);
        budget.checkpoint().unwrap();
        assert_eq!(union.len(), 1);
        let ring = Ring {
            points: union[0].iter().map(|p| Point { x: p.x, y: p.y }).collect(),
        };
        let actual = area2(&ring.points).unwrap() as f64 * policy.quantum_mm.powi(2) / 2.;
        // All interior caps lie within the common rectangle. Only the first and
        // last cap remain: rectangle 132x1 plus one regular 32-gon of radius .5.
        let expected = 132. + 16. * 0.5_f64.powi(2) * (PI / 16.).sin();
        let movement = policy.quantum_mm / 2_f64.sqrt();
        let bound = (264. + PI) * movement + PI * movement.powi(2);
        assert!(
            (actual - expected).abs() <= bound,
            "area {actual}, expected {expected} +/- {bound}"
        );
        let polygons = PolygonSet::from_rings(vec![ring], &policy, &mut budget).unwrap();
        assert!(polygons.regions[0].holes.is_empty());
        let q = Quantizer::new(&policy).unwrap();
        assert!(polygons.contains_point(q.point([64., 0.49]).unwrap()));
        assert!(!polygons.contains_point(q.point([64., 0.51]).unwrap()));
    }

    #[test]
    fn generated_union_keeps_range_cancellation_and_overflow_refusals() {
        let policy = AccuracyPolicy::default();
        let mut paths = vec![capsule(0.)];
        let mut cancelled = work(128 * 1024 * 1024);
        cancelled.cancel();
        assert_eq!(
            PolygonSet::reserve_union_paths(&paths, &policy, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
        paths[0][0].x = policy.max_coordinate_ticks + 1;
        assert_eq!(
            PolygonSet::reserve_union_paths(&paths, &policy, &mut work(128 * 1024 * 1024))
                .unwrap_err()
                .code,
            "coordinate_range"
        );
        assert_eq!(
            backend_bytes(u64::MAX, 1).unwrap_err().code,
            "resource_budget"
        );
        assert_eq!(
            backend_bytes(1, u64::MAX).unwrap_err().code,
            "resource_budget"
        );
    }
}

#[cfg(test)]
mod allocation_peak_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;
    use clipper2_rust::{ClipType, ExecutionMeter, FillRule, Paths64, Point64};
    fn work(bytes: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &ResourceBudget {
                memory_bytes: bytes,
                wall_time_seconds: 30,
                max_candidates: 1,
                max_input_bytes: 1024 * 1024,
            },
            200_000_000,
        )
        .unwrap()
    }
    fn rectangle(x: i64, y: i64, w: i64, h: i64) -> clipper2_rust::Path64 {
        [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
            .map(|(x, y)| Point64::new(x, y))
            .to_vec()
    }
    fn measured_pair(
        label: &str,
        left: &Paths64,
        right: &Paths64,
    ) -> (Paths64, BackendDemand, allocation_evidence::Counts) {
        // Obtain the bound before observing ANY backend allocation. No bound
        // or admission decision is fitted to the measured peak.
        let demand = PolygonSet::actual_path_demand(
            left.iter().chain(right.iter()),
            &AccuracyPolicy::default(),
            &mut work(512 * 1024 * 1024),
            false,
        )
        .unwrap();
        let n: usize = left.iter().chain(right.iter()).map(Vec::len).sum();
        assert_eq!(demand.n, n as u64);
        let bound = backend_bytes(demand.n, demand.k).unwrap();
        assert_eq!(bound, demand.bytes);
        let caller_bytes =
            paths_capacity_bytes(left).unwrap() + paths_capacity_bytes(right).unwrap();
        let (result, counts) = allocation_evidence::measure(|| {
            // Include one real materialized input copy, as boolean()/finish()
            // do. The borrowed fixture arrays remain outside this window and
            // their separately live bytes are included on both sides below.
            let left = left.clone();
            let right = right.clone();
            let meter = ExecutionMeter::new(
                200_000_000,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            );
            let output = clipper2_rust::boolean_op_64_budgeted(
                ClipType::Union,
                FillRule::NonZero,
                &left,
                &right,
                &meter,
            );
            drop(meter);
            output
        });
        let output = result.unwrap();
        assert!(
            !counts.invalid,
            "{label}: allocation bookkeeping overflow/underflow"
        );
        assert!(counts.allocations > 0);
        // Exact escaping-capacity equality detects unaccounted teardown,
        // accidental window allocations and any lost free across this scope.
        assert_eq!(
            counts.live_bytes,
            paths_capacity_bytes(&output).unwrap(),
            "{label}"
        );
        assert!(counts.peak_bytes >= counts.live_bytes);
        assert!(
            counts.peak_bytes + caller_bytes <= bound + 256 + caller_bytes,
            "{label}: actual moving peak {} exceeds arena+meter bound {} (caller {caller_bytes})",
            counts.peak_bytes,
            bound + 256
        );
        eprintln!(
            "allocation evidence {label}: n={} k={} arena_bound={bound} meter_allowance=256 caller_bytes={caller_bytes} measured={counts:?}",
            demand.n, demand.k
        );
        // Exact backend parity guards against allocator instrumentation changing
        // the operation; analytic geometry assertions accompany the cases below.
        assert_eq!(
            output,
            clipper2_rust::boolean_op_64(ClipType::Union, FillRule::NonZero, left, right)
        );
        (output, demand, counts)
    }
    fn strict(paths: Paths64) -> PolygonSet {
        PolygonSet::from_rings(
            paths
                .into_iter()
                .map(|p| Ring {
                    points: p.into_iter().map(|p| Point { x: p.x, y: p.y }).collect(),
                })
                .collect(),
            &AccuracyPolicy::default(),
            &mut work(512 * 1024 * 1024),
        )
        .unwrap()
    }
    fn twice_area(paths: &Paths64) -> i128 {
        paths
            .iter()
            .map(|p| {
                (0..p.len())
                    .map(|i| {
                        let a = p[i];
                        let b = p[(i + 1) % p.len()];
                        i128::from(a.x) * i128::from(b.y) - i128::from(a.y) * i128::from(b.x)
                    })
                    .sum::<i128>()
            })
            .sum()
    }
    #[test]
    fn measured_zero_contact_and_small_unions_fit_the_private_peak_bound() {
        for (name, left, right, regions, area) in [
            ("empty", vec![], vec![], 0, 0),
            (
                "one-square-k0",
                vec![rectangle(0, 0, 100, 100)],
                vec![],
                1,
                10_000,
            ),
            (
                "two-separated-k0",
                vec![rectangle(0, 0, 100, 100)],
                vec![rectangle(300, 0, 100, 100)],
                2,
                20_000,
            ),
        ] {
            let (output, demand, _) = measured_pair(name, &left, &right);
            assert_eq!(demand.k, 0, "{name}");
            assert_eq!(twice_area(&output), 2 * area);
            assert_eq!(strict(output).regions.len(), regions);
        }
        let left = vec![rectangle(0, 0, 100, 100)];
        let right = vec![rectangle(50, 0, 100, 100)];
        let (output, demand, _) = measured_pair("small-collinear", &left, &right);
        assert!(demand.k > 0);
        assert_eq!(twice_area(&output), 30_000);
        assert_eq!(strict(output).regions.len(), 1);
    }
    #[test]
    fn measured_49_aperture_binary_union_includes_moving_peak_and_all_holes() {
        let left: Paths64 = (0..8).map(|i| rectangle(30 * i, 0, 10, 220)).collect();
        let right: Paths64 = (0..8).map(|i| rectangle(0, 30 * i, 220, 10)).collect();
        let (output, demand, counts) = measured_pair("49-apertures", &left, &right);
        assert!(demand.k > 0);
        assert!(
            counts.moving_reallocations > 0,
            "moving allocator must actually be exercised"
        );
        assert_eq!(twice_area(&output), 2 * (220 * 220 - 49 * 20 * 20));
        let polygons = strict(output);
        assert_eq!(polygons.regions.len(), 1);
        assert_eq!(polygons.regions[0].holes.len(), 49);
        for x in (5..220).step_by(10) {
            for y in (5..220).step_by(10) {
                assert_eq!(
                    polygons.contains_point(Point { x, y }),
                    x % 30 < 10 || y % 30 < 10
                );
            }
        }
    }
    #[test]
    fn measured_crossings_collinear_horizontals_and_sort_arenas_fit_peak_bound() {
        let mut left: Paths64 = (0..32).map(|i| rectangle(30 * i, 0, 10, 940)).collect();
        let mut right: Paths64 = (0..32).map(|i| rectangle(0, 30 * i, 940, 10)).collect();
        // Interior duplicate bands add collinear horizontal joins while keeping
        // the grid's exact filled set. Separate tiny squares drive >256 minima
        // with deliberately nonmonotone Y ordering (real stable-sort storage).
        left.extend((0..32).map(|i| rectangle(10, 30 * i, 920, 10)));
        left.extend(
            (0..300)
                .map(|i| rectangle(2000 + 20 * i, if i < 250 { 0 } else { 3 * (i % 7) }, 10, 10)),
        );
        // Nonhorizontal crossing families exercise build_intersect_list and its
        // sort, rather than only do_horizontal's direct edge intersections.
        for i in 0..24 {
            let x = 9000 + 20 * i;
            left.push(
                [(x, 0), (x + 8, 0), (x + 488, 480), (x + 480, 480)]
                    .map(|(x, y)| Point64::new(x, y))
                    .to_vec(),
            );
            right.push(
                [(x + 480, 0), (x + 488, 0), (x + 8, 480), (x, 480)]
                    .map(|(x, y)| Point64::new(x, y))
                    .to_vec(),
            );
        }
        let (output, demand, counts) =
            measured_pair("dense-crossing-collinear-horizontal", &left, &right);
        assert!(demand.n > 1000 && demand.k > 1000);
        assert!(counts.moving_reallocations > 0);
        // These isolated analytic components cannot be changed by the remote
        // diagonal field. Check every aperture and every separated square.
        let polygons = strict(output);
        for i in 0..31 {
            for j in 0..31 {
                assert!(!polygons.contains_point(Point {
                    x: 30 * i + 20,
                    y: 30 * j + 20
                }));
                assert!(polygons.contains_point(Point {
                    x: 30 * i + 5,
                    y: 30 * j + 20
                }));
            }
        }
        for i in 0..300 {
            assert!(polygons.contains_point(Point {
                x: 2005 + 20 * i,
                y: if i < 250 { 5 } else { 3 * (i % 7) + 5 }
            }));
            assert!(!polygons.contains_point(Point {
                x: 2015 + 20 * i,
                y: if i < 250 { 5 } else { 3 * (i % 7) + 5 }
            }));
        }
    }
    #[test]
    fn measured_backend_refusal_releases_all_window_allocations() {
        let paths: Paths64 = (0..8).map(|i| rectangle(i * 30, 0, 10, 220)).collect();
        let demand = PolygonSet::actual_path_demand(
            paths.iter(),
            &AccuracyPolicy::default(),
            &mut work(16 * 1024 * 1024),
            false,
        )
        .unwrap();
        let (result, counts) = allocation_evidence::measure(|| {
            let meter = ExecutionMeter::new(
                64,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
                std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            );
            clipper2_rust::boolean_op_64_budgeted(
                ClipType::Union,
                FillRule::NonZero,
                &paths,
                &vec![],
                &meter,
            )
        });
        assert_eq!(
            result.unwrap_err(),
            clipper2_rust::ExecutionError::WorkLimit
        );
        assert!(!counts.invalid);
        assert!(counts.allocations > 0 && counts.peak_bytes > 0);
        assert_eq!(
            counts.live_bytes, 0,
            "failed backend must retain no partial allocations"
        );
        assert!(counts.peak_bytes <= demand.bytes + 256);
        let (_, next) = allocation_evidence::measure(|| ());
        assert_eq!(next.peak_bytes, 0);
    }

    #[test]
    fn joined_2048_gon_admits_the_closed_round_stroke_and_preserves_full_band() {
        let sides = 2048;
        let radius_ticks = 1_000_000_f64;
        let bead_ticks = 21_000;
        let paths = vec![
            (0..sides)
                .map(|i| {
                    let angle = std::f64::consts::TAU * i as f64 / sides as f64;
                    Point64::new(
                        (radius_ticks * angle.cos()).round_ties_even() as i64,
                        (radius_ticks * angle.sin()).round_ties_even() as i64,
                    )
                })
                .collect(),
        ];
        let original = paths.clone();
        let policy = AccuracyPolicy::default();
        let q = Quantizer::new(&policy).unwrap();
        let certificate = joined_round_certificate(
            &paths,
            bead_ticks,
            100.,
            1_000_000,
            &mut work(32 * 1024 * 1024),
        )
        .unwrap()
        .unwrap();
        let closed_error = (((certificate.arc_error_ticks + certificate.float_error_ticks)
            * policy.quantum_mm
            + q.rounding_bound_mm()
            + 2. * policy.quantum_mm)
            * (1. + 16. * f64::EPSILON))
            .next_up();
        let mut budget = work(32 * 1024 * 1024);
        budget
            .charge(paths_capacity_bytes(&paths).unwrap(), 0)
            .unwrap();
        let (output, error) =
            PolygonSet::stroke_joined_round_paths(&paths, bead_ticks, 100., &policy, &mut budget)
                .unwrap()
                .expect("the joined round stroke must produce the full band");
        assert_eq!(paths, original);
        // No byte allowance declines the exact closed stroke any more, so the
        // open-chain fallback is not taken and the closed error bound holds.
        assert!(
            error <= closed_error,
            "closed={closed_error}, actual={error}; the closed stroke must be admitted"
        );
        assert!(error <= policy.max_boundary_error_mm);
        let polygons = strict(output);
        assert_eq!(polygons.regions.len(), 1);
        assert_eq!(polygons.regions[0].holes.len(), 1);
        assert!(!polygons.contains_point(Point { x: 0, y: 0 }));
        let center_radius = radius_ticks * policy.quantum_mm;
        let bead_radius = q.mm(bead_ticks);
        // Independent analytic circle differs from the exact supplied polygon
        // by its chord sagitta plus input point quantization; do not charge that
        // tessellation difference to, or erase it from, the returned construction.
        let source_error = center_radius * (1. - (std::f64::consts::PI / sides as f64).cos())
            + q.rounding_bound_mm();
        let total_error = error + source_error;
        for (ring, expected) in [
            (&polygons.regions[0].outer, center_radius + bead_radius),
            (&polygons.regions[0].holes[0], center_radius - bead_radius),
        ] {
            for (a, b) in ring.points.iter().zip(ring.points.iter().cycle().skip(1)) {
                let a = [q.mm(a.x), q.mm(a.y)];
                let b = [q.mm(b.x), q.mm(b.y)];
                let v = [b[0] - a[0], b[1] - a[1]];
                let t = (-(a[0] * v[0] + a[1] * v[1]) / (v[0] * v[0] + v[1] * v[1])).clamp(0., 1.);
                let minimum = (a[0] + t * v[0]).hypot(a[1] + t * v[1]);
                let maximum = a[0].hypot(a[1]).max(b[0].hypot(b[1]));
                assert!(
                    (minimum - expected).abs() <= total_error
                        && (maximum - expected).abs() <= total_error,
                    "radial interval {minimum}..{maximum}, expected {expected} +/- {total_error}"
                );
            }
        }
        let actual_area = polygons
            .rings()
            .map(|r| area2(&r.points).unwrap())
            .sum::<i128>() as f64
            * policy.quantum_mm.powi(2)
            / 2.;
        let analytic_area = 4. * std::f64::consts::PI * center_radius * bead_radius;
        let area_error = 4. * std::f64::consts::PI * center_radius * total_error
            + 2. * std::f64::consts::PI * total_error.powi(2);
        assert!((actual_area - analytic_area).abs() <= area_error);
        for i in 0..sides {
            let a = std::f64::consts::TAU * i as f64 / sides as f64;
            let sample = |r: f64| q.point([r * a.cos(), r * a.sin()]).unwrap();
            assert!(
                polygons.contains_point(sample(center_radius)),
                "band missing at {i}"
            );
            assert!(
                !polygons.contains_point(sample(center_radius - bead_radius - 2. * total_error))
            );
            assert!(
                !polygons.contains_point(sample(center_radius + bead_radius + 2. * total_error))
            );
        }
        eprintln!(
            "32MiB open-chain stroke: vertices={sides} closed_error={closed_error} returned_error={error} source_tessellation_bound={source_error} area={actual_area} analytic_area={analytic_area} area_bound={area_error}"
        );
    }
}

#[cfg(test)]
mod ring_candidate_tests {
    use super::*;
    fn work(bytes: u64, units: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &crate::manufacturing::ResourceBudget {
                memory_bytes: bytes,
                wall_time_seconds: 60,
                max_input_bytes: 1024,
                max_candidates: 1,
            },
            units,
        )
        .unwrap()
    }
    fn rect(x: i64, y: i64, w: i64, h: i64) -> Ring {
        Ring {
            points: [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
                .map(|(x, y)| Point { x, y })
                .to_vec(),
        }
    }
    #[test]
    fn ring_index_preserves_all_closed_box_candidates_and_original_order() {
        let mut rings = vec![
            rect(-100, -100, 200, 200),
            rect(0, 0, 10, 10),
            rect(10, 10, 10, 10),
            rect(0, 0, 10, 10),
            rect(5, 5, 20, 20),
            rect(-200, 9, 400, 1),
            rect(-1_000_000_000, 0, 1, 1),
            rect(999_999_999, 0, 1, 1),
        ];
        rings.extend((0..64).map(|i| rect(1000 + 30 * i, 0, 5, 5)));
        let mut budget = work(1024 * 1024, 1_000_000);
        let index = RingCandidateIndex::new(&rings, &mut budget).unwrap();
        budget
            .charge((rings.len() * std::mem::size_of::<usize>()) as u64, 0)
            .unwrap();
        let mut hits = Vec::with_capacity(rings.len());
        // Independent min/max tuples and exhaustive inclusive inequalities.
        let boxes = rings
            .iter()
            .map(|r| {
                (
                    r.points.iter().map(|p| p.x).min().unwrap(),
                    r.points.iter().map(|p| p.y).min().unwrap(),
                    r.points.iter().map(|p| p.x).max().unwrap(),
                    r.points.iter().map(|p| p.y).max().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        for (i, a) in boxes.iter().enumerate() {
            index.query(i, &mut hits, &mut budget).unwrap();
            let expected = boxes
                .iter()
                .enumerate()
                .filter(|(_, b)| a.0 <= b.2 && b.0 <= a.2 && a.1 <= b.3 && b.1 <= a.3)
                .map(|(j, _)| j)
                .collect::<Vec<_>>();
            assert_eq!(hits, expected);
            for (j, b) in boxes.iter().enumerate() {
                assert_eq!(
                    index.encloses(j, i),
                    b.0 <= a.0 && b.1 <= a.1 && b.2 >= a.2 && b.3 >= a.3
                );
            }
        }
    }
    #[test]
    fn indexed_2048_holes_preserve_geometry_with_fixed_work_and_memory() {
        let policy = AccuracyPolicy::default();
        let mut rings = vec![rect(-2, -2, 1284, 644)];
        for y in 0..32 {
            for x in 0..64 {
                let mut r = rect(20 * x, 20 * y, 10, 10);
                r.points.reverse();
                rings.push(r);
            }
        }
        let mut budget = work(8 * 1024 * 1024, 1_000_000);
        let result = PolygonSet::from_rings(rings, &policy, &mut budget).unwrap();
        assert_eq!(result.regions.len(), 1);
        assert_eq!(result.regions[0].holes.len(), 2048);
        let expected = (1284 * 644 - 2048 * 100) as f64 * policy.quantum_mm.powi(2);
        assert!((result.area_mm2(&policy).unwrap() - expected).abs() < 1e-15);
        assert!(budget.backend_allowance().0 > 0);
        for y in 0..32 {
            for x in 0..64 {
                assert!(!result.contains_point(Point {
                    x: 20 * x + 5,
                    y: 20 * y + 5
                }));
                assert!(result.contains_point(Point {
                    x: 20 * x + 15,
                    y: 20 * y + 5
                }));
            }
        }
    }
    #[test]
    fn ring_index_scratch_honours_cancellation_and_unreserved_output_refusal() {
        let rings = (0..32).map(|i| rect(10 * i, 0, 5, 5)).collect::<Vec<_>>();
        let bytes = 1024 * 1024;
        let mut b = work(bytes, 100_000);
        b.temporary(|b| {
            let _index = RingCandidateIndex::new(&rings, b)?;
            Ok(((), 0))
        })
        .unwrap();
        let mut cancelled = work(bytes, 100_000);
        cancelled.cancel();
        assert_eq!(
            RingCandidateIndex::new(&rings, &mut cancelled)
                .err()
                .unwrap()
                .code,
            "cancelled"
        );
        let mut b = work(bytes, 100_000);
        let index = RingCandidateIndex::new(&rings, &mut b).unwrap();
        let mut hits = Vec::with_capacity(rings.len());
        assert_eq!(
            index.query(0, &mut hits, &mut cancelled).unwrap_err().code,
            "cancelled"
        );
        assert_eq!(
            index.query(0, &mut Vec::new(), &mut b).unwrap_err().code,
            "resource_budget"
        );
    }
    #[test]
    fn polygon_retained_bytes_include_unused_generated_contact_capacity() {
        let mut set = PolygonSet::empty();
        let before = set.retained_bytes().unwrap();
        set.generated_hole_contacts = Vec::with_capacity(17);
        set.generated_hole_contacts.push(Point { x: 1, y: 2 });
        assert_eq!(
            set.retained_bytes().unwrap() - before,
            (set.generated_hole_contacts.capacity() * std::mem::size_of::<Point>()) as u64
        );
    }
}

#[cfg(test)]
mod contact_forest_tests {
    use super::*;
    fn budget(bytes: u64, work: u64) -> WorkBudget {
        WorkBudget::with_work_limit(
            &crate::manufacturing::ResourceBudget {
                memory_bytes: bytes,
                wall_time_seconds: 30,
                max_candidates: 1,
                max_input_bytes: 1024,
            },
            work,
        )
        .unwrap()
    }
    #[test]
    fn incidence_forest_charges_scratch_work_and_never_retries_exhaustion() {
        let p = Point { x: 10, y: 20 };
        // Repeated edge-pair observations are one incidence, and the four
        // holes meeting one contact point are a star, not six hole-pair edges.
        let original = vec![
            (p, 0),
            (p, 1),
            (p, 0),
            (p, 2),
            (p, 1),
            (p, 3),
            (p, 2),
            (p, 3),
        ];
        let mut b = budget(4096, 1000);
        b.temporary(|b| {
            b.charge(
                (original.len() * std::mem::size_of::<(Point, usize)>()) as u64,
                1,
            )?;
            let mut graph = original.clone();
            validate_hole_contact_forest(&mut graph, 4, b)?;
            assert_eq!(graph, vec![(p, 0), (p, 1), (p, 2), (p, 3)]);
            Ok(((), 0))
        })
        .unwrap();
        let mut cancelled = budget(4096, 1000);
        cancelled.cancel();
        assert_eq!(
            validate_hole_contact_forest(&mut original.clone(), 4, &mut cancelled)
                .unwrap_err()
                .code,
            "cancelled"
        );
    }
}

#[cfg(test)]
mod tolerant_generated_tests {
    use super::*;
    use crate::manufacturing::ResourceBudget;

    fn work() -> WorkBudget {
        WorkBudget::new(&ResourceBudget {
            memory_bytes: 256 * 1024 * 1024,
            wall_time_seconds: 30,
            max_candidates: 1,
            max_input_bytes: 1024 * 1024,
        })
        .unwrap()
    }
    fn ring(points: &[(i64, i64)]) -> Ring {
        Ring {
            points: points.iter().map(|&(x, y)| Point { x, y }).collect(),
        }
    }
    fn nonzero_area2(set: &PolygonSet) -> i128 {
        set.rings().map(|r| area2(&r.points).unwrap()).sum()
    }

    /// A difference that removes a triangle whose apex lies on the operand's
    /// boundary leaves a hole touching its containing outer at one vertex: a
    /// valid NonZero domain the strict representation refuses. The tolerant
    /// path separates that single vertex by the nearest lattice point inside
    /// the hole wedge, reports it with the original hole walk, and folds the
    /// displacement into the error bound; nothing else moves.
    #[test]
    fn a_hole_touching_its_containing_outer_is_separated_and_reported() {
        let policy = AccuracyPolicy::default();
        let mut b = work();
        let square = PolygonSet::from_rings(
            vec![ring(&[(0, 0), (10_000, 0), (10_000, 10_000), (0, 10_000)])],
            &policy,
            &mut b,
        )
        .unwrap();
        let apex = Point { x: 5_000, y: 0 };
        let notch = PolygonSet::from_rings(
            vec![ring(&[(5_000, -3_000), (8_000, 3_000), (2_000, 3_000)])],
            &policy,
            &mut b,
        )
        .unwrap();
        // The strict representation cannot hold the pinch.
        let strict = super::super::generated::normalize_generated_rings(
            vec![
                ring(&[(0, 0), (10_000, 0), (10_000, 10_000), (0, 10_000)]),
                ring(&[(5_000, 0), (2_000, 3_000), (8_000, 3_000)]),
            ],
            &policy,
            0.,
            &mut b,
        )
        .unwrap_err();
        assert_eq!(strict.code, "touching_contours", "{}", strict.message);
        // The crate-level entry point (used by the wall sweep) is tolerant.
        let (tolerant, report) = super::super::normalize_generated_rings(
            vec![
                ring(&[(0, 0), (10_000, 0), (10_000, 10_000), (0, 10_000)]),
                ring(&[(5_000, 0), (2_000, 3_000), (8_000, 3_000)]),
            ],
            &policy,
            0.,
            &mut b,
        )
        .unwrap();
        assert_eq!(tolerant.regions.len(), 1);
        assert_eq!(tolerant.regions[0].holes.len(), 1);
        assert!(!tolerant.regions[0].holes[0].points.contains(&apex));
        assert!(
            report
                .orientation_corrections
                .iter()
                .any(|c| c.domain_equivalence.starts_with("pinch_separated"))
        );
        // The same domain produced by a real Boolean is admitted with a report.
        let wedge = PolygonSet::from_rings(
            vec![ring(&[(5_000, 0), (8_000, 3_000), (2_000, 3_000)])],
            &policy,
            &mut b,
        )
        .unwrap();
        let op = square
            .boolean(&wedge, BooleanOp::Difference, &policy, &mut b)
            .unwrap();
        let out = &op.polygons;
        assert_eq!(out.regions.len(), 1);
        assert_eq!(out.regions[0].holes.len(), 1);
        let hole = &out.regions[0].holes[0];
        assert!(!hole.points.contains(&apex), "{hole:?}");
        // The hole keeps its other two vertices exactly; the apex moved one
        // diagonal-or-axis step strictly into the hole (upwards here).
        for p in [Point { x: 8_000, y: 3_000 }, Point { x: 2_000, y: 3_000 }] {
            assert!(hole.points.contains(&p), "{hole:?}");
        }
        let moved: Vec<_> = hole
            .points
            .iter()
            .filter(|p| p.y < 3_000)
            .copied()
            .collect();
        assert_eq!(moved.len(), 1);
        let d2 = (moved[0].x - apex.x).pow(2) + (moved[0].y - apex.y).pow(2);
        assert!(moved[0].y > 0 && d2 <= 2, "{moved:?}");
        let corrections = &op.generated_topology.orientation_corrections;
        assert_eq!(corrections.len(), 1, "{corrections:?}");
        let c = &corrections[0];
        assert!(c.domain_equivalence.starts_with("pinch_separated"));
        assert!(c.original.points.contains(&apex), "record keeps the original walk");
        assert!(c.boundary_displacement_mm <= 2f64.sqrt() * policy.quantum_mm * (1. + 1e-12));
        assert!(c.nonzero_filled_area_change_mm2 > 0., "the hole only shrinks");
        assert!(!op.generated_topology.recomposed_walks.is_empty());
        assert!(
            out.boundary_error_bound_mm >= c.boundary_displacement_mm,
            "{} {}",
            out.boundary_error_bound_mm,
            c.boundary_displacement_mm
        );
        // Filled area differs from the exact difference only by the thin
        // triangles next to the moved apex (<= edge length x displacement).
        let exact = nonzero_area2(&square) - nonzero_area2(&wedge);
        let changed = nonzero_area2(out) - exact;
        assert!(changed > 0 && changed <= 2 * 2 * 4_300 * 2, "{changed}");
        // A validated output re-validates unchanged.
        out.validate(&policy, &mut b).unwrap();
        // Untouched operands are not affected by the tolerant path.
        let clean = square
            .boolean(&notch, BooleanOp::Difference, &policy, &mut b)
            .unwrap();
        assert!(clean.generated_topology.orientation_corrections.is_empty());
        assert!(clean.generated_topology.recomposed_walks.is_empty());
    }

    /// A generated figure-eight whose lobes cancel in signed area is refused
    /// strictly (it cannot be discarded as a zero-area cycle); the NonZero
    /// recomposition fills both lobes, keeps the walk in the report and adds
    /// only the union's two quanta to the error bound.
    #[test]
    fn a_self_crossing_generated_walk_is_recomposed_under_the_fill_rule() {
        let policy = AccuracyPolicy::default();
        let mut b = work();
        let rings = vec![
            ring(&[(0, 0), (10_000, 0), (10_000, 10_000), (0, 10_000)]),
            ring(&[(20_000, 0), (21_000, 1_000), (21_000, 0), (20_000, 1_000)]),
        ];
        let refusal =
            super::super::generated::normalize_generated_rings(rings.clone(), &policy, 0., &mut b)
                .unwrap_err();
        assert_eq!(refusal.code, "self_intersecting_contour", "{}", refusal.message);
        assert!(tolerable_generated_refusal(&refusal.code));
        let (set, topology) =
            tolerant_generated_assembly(rings.clone(), &policy, 0., refusal, &mut b).unwrap();
        // Square plus both lobes (250000 ticks^2 each), touching at the crossing.
        assert_eq!(set.regions.len(), 3);
        assert_eq!(nonzero_area2(&set), 2 * (100_000_000 + 2 * 250_000));
        assert_eq!(topology.recomposed_walks.first(), Some(&rings));
        assert!(topology.orientation_corrections.is_empty());
        assert!(
            (set.boundary_error_bound_mm - 2. * policy.quantum_mm).abs() < 1e-15,
            "{}",
            set.boundary_error_bound_mm
        );
        set.validate(&policy, &mut b).unwrap();
    }

    #[test]
    fn wedge_interior_point_respects_convex_reflex_and_straight_vertices() {
        let p = |x, y| Point { x, y };
        // CW convex corner (-100,0)->(0,0)->(0,-100): the region lies right of
        // both edges, the third quadrant; the nearest such point is diagonal.
        assert_eq!(
            wedge_interior_point(p(-100, 0), p(0, 0), p(0, -100), -1),
            Some(p(-1, -1))
        );
        // CCW convex corner (0,100)->(0,0)->(100,0): the first quadrant.
        assert_eq!(
            wedge_interior_point(p(0, 100), p(0, 0), p(100, 0), 1),
            Some(p(1, 1))
        );
        // A CW hole with a narrow convex wedge (slopes 0.1..0.4 towards -x)
        // needs a point three ticks away.
        let (a, b) = (p(-1000, 400), p(-1000, 100));
        let narrow = wedge_interior_point(a, p(0, 0), b, -1).unwrap();
        assert_eq!(narrow, p(-3, 1));
        assert!(orient(a, p(0, 0), narrow) < 0 && orient(p(0, 0), b, narrow) < 0);
        // A wedge with no lattice point within the search radius is None.
        assert_eq!(
            wedge_interior_point(p(-1000, 250), p(0, 0), p(-1000, 100), -1),
            None
        );
        // Reflex vertex: any point on the region side of either edge.
        let reflex = wedge_interior_point(p(0, -100), p(0, 0), p(100, 0), 1).unwrap();
        assert!(
            orient(p(0, -100), p(0, 0), reflex) > 0 || orient(p(0, 0), p(100, 0), reflex) > 0,
            "{reflex:?}"
        );
        // Straight vertex: the one half-plane; a reversal has none.
        let straight = wedge_interior_point(p(-100, 0), p(0, 0), p(100, 0), 1).unwrap();
        assert!(straight.y > 0, "{straight:?}");
        assert_eq!(wedge_interior_point(p(-100, 0), p(0, 0), p(-50, 0), 1), None);
    }
}
