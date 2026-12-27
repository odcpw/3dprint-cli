//! Retained in-memory checkpoint admission, not a peak Engine allocator.
//! Typed vectors use actual capacity, hash tables use their exposed capacity
//! and pinned SwissTable bucket/control layout, trees use a conservative node
//! per entry bound. JSON object capacity is opaque: Engine-owned JSON is built
//! compactly at entry; subsequent generated metadata is append-only. Reserve
//! the existing 128-byte-per-JSON-byte tree allowance plus visible spare buffers.
use super::{Checkpoint, budget_error, error};
use crate::{planar::WorkBudget, simulation::SimFailure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::{BuildHasher, Hash},
    mem::{align_of, size_of},
};
pub(crate) type Result<T> = std::result::Result<T, SimFailure>;
pub(crate) struct Meter<'a> {
    bytes: u64,
    work: u64,
    budget: &'a WorkBudget,
}
impl<'a> Meter<'a> {
    pub(crate) fn add(&mut self, n: usize) -> Result<()> {
        self.budget.checkpoint().map_err(budget_error)?;
        self.bytes = self.bytes.checked_add(n as u64).ok_or_else(overflow)?;
        self.work = self.work.checked_add(1).ok_or_else(overflow)?;
        Ok(())
    }
    pub(crate) fn vec<T>(&mut self, v: &Vec<T>) -> Result<()> {
        self.add(
            v.capacity()
                .checked_mul(size_of::<T>())
                .ok_or_else(overflow)?,
        )
    }
    pub(crate) fn string(&mut self, s: &String) -> Result<()> {
        self.add(s.capacity())
    }
    pub(crate) fn map<K: Eq + Hash, V, S: BuildHasher>(
        &mut self,
        v: &HashMap<K, V, S>,
    ) -> Result<()> {
        if v.capacity() == 0 {
            return Ok(());
        }
        // ceil(cap*8/7) then power of two also overbounds small 4/8-bucket
        // tables. Tuple size includes all K/V padding; alignment covers the
        // payload-to-controls gap; trailing SIMD controls need at most 16.
        self.hash_capacity::<K, V>(v.capacity())
    }
    pub(crate) fn restored_map<K: Eq + Hash, V, S: BuildHasher>(
        &mut self,
        v: &HashMap<K, V, S>,
        peak_entries: usize,
    ) -> Result<()> {
        // Field temporarily removes/reinserts columns. SwissTable capacity()
        // subtracts tombstones, so it is not alone an allocation upper bound.
        // All column keys remain in Field.order. On tombstone exhaustion pinned
        // hashbrown rehashes in place if new_items<=full_capacity/2; otherwise
        // reserve requests at most 2*peak_items before power-of-two rounding.
        // Use that historical count as well as the observable capacity. No
        // physical map is rebuilt, sorted, shrunk or given a new RandomState.
        let cap = peak_entries
            .checked_add(1)
            .and_then(|n| n.checked_mul(2))
            .ok_or_else(overflow)?;
        self.hash_capacity::<K, V>(v.capacity().max(cap))
    }
    fn hash_capacity<K, V>(&mut self, capacity: usize) -> Result<()> {
        let n = capacity
            .checked_mul(8)
            .and_then(|n| n.checked_add(6))
            .ok_or_else(overflow)?
            / 7;
        let buckets = n.checked_next_power_of_two().ok_or_else(overflow)?;
        let bytes = buckets
            .checked_mul(size_of::<(K, V)>().checked_add(1).ok_or_else(overflow)?)
            .and_then(|n| n.checked_add(16 + align_of::<(K, V)>()))
            .ok_or_else(overflow)?;
        self.add(bytes)
    }
    fn tree<K, V>(&mut self, n: usize) -> Result<()> {
        // Rust BTree's degree-six nodes: <=11 keys/values, <=12 edges.
        // 64 bytes overbounds parent/length/index/alignment headers. At most
        // 2*n+1 nodes includes an allocated empty root and deliberately
        // overcounts every internal node; no unobservable Vec capacity claim.
        let node = 11usize
            .checked_mul(
                size_of::<K>()
                    .checked_add(size_of::<V>())
                    .ok_or_else(overflow)?,
            )
            .and_then(|x| x.checked_add(12 * size_of::<usize>() + 64 + 2 * align_of::<(K, V)>()))
            .ok_or_else(overflow)?;
        self.add(
            n.checked_mul(2)
                .and_then(|x| x.checked_add(1))
                .and_then(|x| x.checked_mul(node))
                .ok_or_else(overflow)?,
        )
    }
    pub(crate) fn btree<K, V>(&mut self, v: &BTreeMap<K, V>) -> Result<()> {
        self.tree::<K, V>(v.len())
    }
    pub(crate) fn set<K>(&mut self, v: &BTreeSet<K>) -> Result<()> {
        self.tree::<K, ()>(v.len())
    }
    pub(crate) fn json(&mut self, v: &Value) -> Result<()> {
        // Reuse the existing canonical_json_scratch conservative opaque-Value
        // tree allowance, without allocating or hashing a second tree. Typed
        // vectors elsewhere are measured by actual capacity. This includes map
        // node/hash-index slack for compact/append-only Engine metadata.
        struct Count<'a> {
            bytes: usize,
            budget: &'a WorkBudget,
        }
        impl std::io::Write for Count<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.budget.checkpoint().map_err(std::io::Error::other)?;
                self.bytes = self
                    .bytes
                    .checked_add(bytes.len())
                    .ok_or_else(|| std::io::Error::other("checkpoint JSON size overflow"))?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut count = Count {
            bytes: 0,
            budget: self.budget,
        };
        let result = serde_json::to_writer(&mut count, v);
        // Preserve cancellation/deadline precedence over serializer I/O errors.
        self.budget.checkpoint().map_err(budget_error)?;
        result.map_err(|_| overflow())?;
        self.add(
            count
                .bytes
                .checked_mul(128)
                .and_then(|n| n.checked_add(16 * 1024))
                .ok_or_else(overflow)?,
        )?;
        self.json_spare(v)
    }
    fn json_spare(&mut self, v: &Value) -> Result<()> {
        match v {
            Value::String(s) => self.add(s.capacity() - s.len()),
            Value::Array(a) => {
                self.add(
                    (a.capacity() - a.len())
                        .checked_mul(size_of::<Value>())
                        .ok_or_else(overflow)?,
                )?;
                for v in a {
                    self.json_spare(v)?;
                }
                Ok(())
            }
            Value::Object(m) => {
                for (k, v) in m {
                    self.add(k.capacity() - k.len())?;
                    self.json_spare(v)?;
                }
                Ok(())
            }
            _ => self.add(0),
        }
    }
}
fn overflow() -> SimFailure {
    error(
        "resource_budget",
        "Checkpoint retained-capacity arithmetic overflow",
        1,
    )
}
/// Remove unobservable spare JSON map capacity in the CHECKPOINT entry only.
/// Values, key order, float bits and strings remain unchanged; no physical
/// state is rebuilt. This runs before Engine exists, never during resume.
pub(crate) fn compact(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut out = serde_json::Map::with_capacity(m.len());
            for (k, v) in m {
                out.insert(k.clone(), compact(v));
            }
            Value::Object(out)
        }
        Value::Array(v) => Value::Array(v.iter().map(compact).collect()),
        _ => v.clone(),
    }
}
pub(super) fn retained(c: &Checkpoint) -> Result<(u64, u64)> {
    let mut m = Meter {
        bytes: size_of::<Checkpoint>() as u64,
        work: 0,
        budget: &c.budget,
    };
    for s in [&c.binding, &c.timing_sha256, &c.prefix_sha256] {
        m.string(s)?;
    }
    m.set(&c.seen_support_objects)?;
    for s in &c.seen_support_objects {
        m.string(s)?;
    }
    m.vec(&c.timed.moves)?;
    for t in &c.timed.moves {
        m.string(&t.move_data.role)?;
        m.string(&t.move_data.object_name)?;
        if let Some(s) = &t.move_data.macro_name {
            m.string(s)?;
        }
        if let Some(p) = &t.profile {
            m.vec(&p.phases)?;
        }
    }
    m.vec(&c.timed.unresolved)?;
    for g in &c.timed.unresolved {
        m.string(&g.name)?;
    }
    m.vec(&c.timed.issues)?;
    for v in &c.timed.issues {
        m.json(v)?;
    }
    let e = &c.engine;
    // No `..`: adding a field requires revisiting retained-heap admission.
    let crate::sim_engine::engine::Engine {
        view: _,
        limits: _,
        model: _,
        ambient_c: _,
        bed_c: _,
        filament_area_mm2: _,
        density_kg_m3: _,
        density_source: _,
        specific_heat: _,
        k_part: _,
        glass_c: _,
        nozzle_default_c: _,
        nozzle_mm: _,
        land_mm: _,
        max_flow: _,
        compliance_scale: _,
        element_mm: _,
        raster_mm: _,
        max_elements: _,
        margin_mm: _,
        dynamics: _,
        thermal_mode: _,
        nozzle: _,
        reference_nozzle: _,
        hotend: _,
        extruders: _,
        ringing: _,
        field: _,
        handles: _,
        trajectories: _,
        surfaces: _,
        rasters: _,
        level_z: _,
        surface_cells: _,
        first_bottom_mm: _,
        chain: _,
        position: _,
        tool: _,
        last_extrude_line: _,
        last_on_support: _,
        carry_mm3: _,
        carried_mm3: _,
        capped_mm3: _,
        capped_beads: _,
        ooze_mm3: _,
        commanded_mm3: _,
        delivered_mm3: _,
        skipped: _,
        roles_seen: _,
        observed_conditions: _,
        operating_envelope: _,
        contact_events: _,
        geometry_feedback: _,
        live_geometry: _,
        surface_tension: _,
        air: _,
        viscosity: _,
        plateau_pa: _,
        swell: _,
        h_body: _,
        surface_cell_mm: _,
        surface_depth_mm: _,
        roads: _,
    } = e;
    let v = &e.view;
    // No `..`: adding a field requires revisiting retained-heap admission.
    let crate::simulation::SimView {
        x0: _,
        y0: _,
        x1: _,
        y1: _,
        z: _,
        width: _,
        height: _,
        area: _,
        support: _,
        lateral: _,
        gap: _,
        substrate_c: _,
        weld: _,
        sag: _,
        droop: _,
        flow: _,
        value: _,
        melt_c: _,
        flow_ratio: _,
        fill_top: _,
        fill_bottom: _,
        bulge: _,
        off_x: _,
        off_y: _,
        cmd_flow: _,
        width0: _,
        weld_lumped: _,
        contact: _,
        vit_sub: _,
        ambient_at_deposition: _,
        line: _,
        tool: _,
        chains: _,
        under: _,
        cls: _,
        rests: _,
        severity: _,
        regime: _,
        outer: _,
        depth: _,
        t: _,
        object_id: _,
        object_names: _,
        strings: _,
        blobs: _,
        model: _,
        look: _,
        settings: _,
        limits: _,
        flags: _,
        region: _,
        ambient: _,
        glass: _,
        element_mm: _,
        raster_mm: _,
    } = v;
    for a in [
        &v.x0,
        &v.y0,
        &v.x1,
        &v.y1,
        &v.z,
        &v.width,
        &v.height,
        &v.area,
        &v.support,
        &v.lateral,
        &v.gap,
        &v.substrate_c,
        &v.weld,
        &v.sag,
        &v.droop,
        &v.flow,
        &v.value,
        &v.melt_c,
        &v.flow_ratio,
        &v.fill_top,
        &v.fill_bottom,
        &v.bulge,
        &v.off_x,
        &v.off_y,
        &v.cmd_flow,
        &v.width0,
        &v.weld_lumped,
        &v.contact,
        &v.vit_sub,
        &v.ambient_at_deposition,
        &v.t,
    ] {
        m.vec(a)?;
    }
    for a in [
        &v.line,
        &v.chains,
        &v.under,
        &v.depth,
        &v.object_id,
        &v.flags,
    ] {
        m.vec(a)?;
    }
    for a in [&v.cls, &v.rests, &v.severity, &v.regime, &v.outer] {
        m.vec(a)?;
    }
    m.vec(&v.tool)?;
    m.vec(&v.object_names)?;
    for s in &v.object_names {
        m.string(s)?;
    }
    for a in [&v.strings, &v.blobs, &e.contact_events] {
        m.vec(a)?;
        for v in a {
            m.json(v)?;
        }
    }
    for v in [
        &v.model,
        &v.look,
        &v.settings,
        &v.limits,
        &e.model,
        &e.limits,
    ] {
        m.json(v)?;
    }
    m.string(&e.thermal_mode)?;
    e.nozzle.checkpoint_heap(&mut m)?;
    e.reference_nozzle.checkpoint_heap(&mut m)?;
    if let Some(h) = &e.hotend {
        h.checkpoint_heap(&mut m)?;
    }
    m.map(&e.extruders)?;
    for x in e.extruders.values() {
        x.nozzle.checkpoint_heap(&mut m)?;
        if let Some(h) = &x.hotend {
            h.checkpoint_heap(&mut m)?;
        }
        m.string(&x.pa_source)?;
        m.string(&x.compliance_source)?;
    }
    e.ringing.checkpoint_heap(&mut m)?;
    if let Some(f) = &e.field {
        f.checkpoint_heap(&mut m)?;
    }
    m.vec(&e.handles)?;
    for h in &e.handles {
        m.vec(h)?;
    }
    m.vec(&e.trajectories)?;
    m.vec(&e.surfaces)?;
    m.vec(&e.level_z)?;
    m.vec(&e.roads)?;
    m.btree(&e.rasters)?;
    for r in e.rasters.values() {
        r.checkpoint_heap(&mut m)?;
    }
    m.map(&e.surface_cells)?;
    m.map(&e.roles_seen)?;
    for s in e.roles_seen.keys() {
        m.string(s)?;
    }
    m.btree(&e.observed_conditions)?;
    for s in e.observed_conditions.keys() {
        m.string(s)?;
    }
    m.btree(&e.operating_envelope)?;
    for s in e.operating_envelope.keys() {
        m.string(s)?;
    }
    e.live_geometry.checkpoint_heap(&mut m)?;
    // WorkBudget's Arc control block (inline WorkBudget counted above).
    m.add(
        size_of::<std::sync::atomic::AtomicBool>() + 2 * size_of::<usize>() + align_of::<usize>(),
    )?;
    Ok((m.bytes, m.work))
}

// The host keeps the original budget, cancellation and capacity arithmetic.
impl f3dprintsim::memory::CapacityMeter for Meter<'_> {
    fn vec<T>(&mut self, value: &Vec<T>) -> Result<()> { Meter::vec(self, value) }
    fn map<K: Eq + Hash, V, S: BuildHasher>(&mut self, value: &HashMap<K,V,S>) -> Result<()> {
        Meter::map(self, value)
    }
    fn restored_map<K: Eq + Hash, V, S: BuildHasher>(&mut self, value: &HashMap<K,V,S>, peak: usize) -> Result<()> {
        Meter::restored_map(self, value, peak)
    }
}
