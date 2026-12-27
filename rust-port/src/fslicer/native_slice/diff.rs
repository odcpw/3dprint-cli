//! Per-layer, role-attributed measurement of deposition paths and the A/B
//! comparison between two of them (`slice-diff A B --by layer`).
//!
//! Both inputs go through the FS02 import route (`deposition::import_gcode`):
//! a native package directory is read through its retained `native.gcode`
//! (plus `sections.json` when present, for the source outline), a donor file
//! is read as it is. Arcs are subdivided at 1.0 mm / 0.01 mm chord so that a
//! "path" here is the same straight extruding span `3dp print-intel` counts.
//!
//! These are measurements. They authorise nothing and prove no native quality.
use crate::deposition as d;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

/// print-intel subdivides arcs at this step and chord error (`print_intel.rs`,
/// `Parser::new(1.0, 0.01, ..)`); the same numbers keep the path counts equal.
pub const ARC_STEP_MM: f64 = 1.0;
pub const ARC_CHORD_ERROR_MM: f64 = 0.01;
/// Layers are keyed by the deposition Z rounded to this quantum.
pub const Z_KEY_QUANTUM_MM: f64 = 1e-3;
/// Default raster cell for the over/underfill measurement (RESEARCH.md §7.4:
/// a 5–20 µm raster is the O(area) way to answer coverage questions).
pub const DEFAULT_RASTER_CELL_UM: f64 = 15.0;
/// Upper bound on raster cells per layer; above it the measurement is refused
/// with a hint to coarsen the cell instead of silently degrading.
pub const MAX_RASTER_CELLS: usize = 64_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffError {
    pub code: String,
    pub message: String,
}
impl std::fmt::Display for DiffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}
impl std::error::Error for DiffError {}
fn fail(code: &str, message: impl Into<String>) -> DiffError {
    DiffError {
        code: code.into(),
        message: message.into(),
    }
}
impl From<d::DepositionFailure> for DiffError {
    fn from(e: d::DepositionFailure) -> Self {
        fail(&e.code, e.message)
    }
}
pub type Result<T> = std::result::Result<T, DiffError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    NativePackage,
    Gcode,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiftedSource {
    pub path: PathBuf,
    pub kind: SourceKind,
    pub gcode: PathBuf,
    pub gcode_sha256: String,
    pub filament_diameter_mm: f64,
    pub filament_diameter_origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sections: Option<PathBuf>,
}

/// One straight extruding span in the plate frame (mm).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Span {
    pub start: [f64; 2],
    pub end: [f64; 2],
    pub z_mm: f64,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height_mm: Option<f64>,
    /// Command volume after retract recovery (FS02 `deposited_command_mm3`).
    pub mm3: f64,
    pub filament_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_line: Option<usize>,
}
impl Span {
    pub fn length_mm(&self) -> f64 {
        (self.end[0] - self.start[0]).hypot(self.end[1] - self.start[1])
    }
    /// Bead width for the footprint: the annotated width, else the width
    /// implied by the command volume over the annotated height.
    pub fn footprint_width_mm(&self) -> Option<f64> {
        if let Some(w) = self.width_mm {
            return Some(w);
        }
        let length = self.length_mm();
        match self.height_mm {
            Some(h) if h > 0.0 && length > 0.0 => Some(self.mm3 / (length * h)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RoleStats {
    pub paths: usize,
    pub length_mm: f64,
    pub filament_mm: f64,
    pub mm3: f64,
    /// Nominal swept area Σ length × width (no union; overlaps count twice).
    pub area_mm2: f64,
    /// Paths whose width could not be established; excluded from `area_mm2`.
    pub width_unknown_paths: usize,
}
impl RoleStats {
    fn add(&mut self, span: &Span) {
        self.paths += 1;
        let length = span.length_mm();
        self.length_mm += length;
        self.filament_mm += span.filament_mm;
        self.mm3 += span.mm3;
        match span.footprint_width_mm() {
            Some(w) => self.area_mm2 += length * w,
            None => self.width_unknown_paths += 1,
        }
    }
    fn merge(&mut self, other: &RoleStats) {
        self.paths += other.paths;
        self.length_mm += other.length_mm;
        self.filament_mm += other.filament_mm;
        self.mm3 += other.mm3;
        self.area_mm2 += other.area_mm2;
        self.width_unknown_paths += other.width_unknown_paths;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Region {
    pub outer: Vec<[f64; 2]>,
    pub holes: Vec<Vec<[f64; 2]>>,
}

/// Source section outline of one layer, in mm, plate frame.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outline {
    pub slab_index: u32,
    pub regions: Vec<Region>,
    /// Shoelace area of the outers minus the holes.
    pub area_mm2: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Layer {
    pub index: usize,
    pub z_mm: f64,
    pub roles: BTreeMap<String, RoleStats>,
    pub total: RoleStats,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<Outline>,
    #[serde(skip)]
    pub spans: Vec<Span>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Lifted {
    pub source: LiftedSource,
    pub layers: Vec<Layer>,
    pub roles: BTreeMap<String, RoleStats>,
    pub total: RoleStats,
    /// Donor `LAYER_CHANGE`/`CHANGE_LAYER`/`LAYER:` markers seen by the importer.
    pub layer_markers: usize,
    pub events_without_volume: usize,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LiftOptions {
    pub filament_diameter_mm: Option<f64>,
    pub sections: Option<PathBuf>,
    pub limits: d::Limits,
}
impl Default for LiftOptions {
    fn default() -> Self {
        Self {
            filament_diameter_mm: None,
            sections: None,
            limits: d::Limits::default(),
        }
    }
}

/// Donor role vocabularies collapse onto the QIDI names so that a QIDI and a
/// Prusa file of the same part tabulate under the same keys.
pub fn canonical_role(role: &str) -> &str {
    match role {
        "External perimeter" => "Outer wall",
        "Perimeter" => "Inner wall",
        "Internal infill" => "Sparse infill",
        "Solid infill" => "Internal solid infill",
        "Top solid infill" => "Top surface",
        "Bridge infill" => "Bridge",
        "Overhang perimeter" => "Overhang wall",
        "Gap fill" => "Gap infill",
        "Support material" => "Support",
        "Support material interface" => "Support interface",
        "Wipe tower" => "Prime tower",
        "Skirt/Brim" => "Skirt",
        _ => role,
    }
}

fn z_key(z: f64) -> i64 {
    (z / Z_KEY_QUANTUM_MM).round() as i64
}

/// Two spans chain into one path when the next starts where this one ends
/// (1e-6 mm: parsed G-code endpoints are identical, computed ones may differ
/// by rounding) and share the role.
pub fn chains(span: &Span, next: &Span) -> bool {
    next.role == span.role
        && (next.start[0] - span.end[0]).abs() <= 1e-6
        && (next.start[1] - span.end[1]).abs() <= 1e-6
}

/// `; filament_diameter = 1.75` (Prusa/Orca config block, may list several
/// extruders) or `; filament_diameter: 1.75` (QIDI header block).
fn header_filament_diameter(path: &Path) -> Result<Option<f64>> {
    let file = fs::File::open(path).map_err(|e| fail("missing_input", e.to_string()))?;
    for line in BufReader::new(file).split(b'\n') {
        let line = line.map_err(|e| fail("read_failed", e.to_string()))?;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        let Some(note) = text.strip_prefix(';') else {
            continue;
        };
        let note = note.trim();
        let Some(rest) = note.strip_prefix("filament_diameter") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(value) = rest.strip_prefix('=').or_else(|| rest.strip_prefix(':')) else {
            continue;
        };
        let first = value.trim().split(',').next().unwrap_or("").trim();
        if let Ok(d) = first.parse::<f64>()
            && d.is_finite()
            && d > 0.0
        {
            return Ok(Some(d));
        }
    }
    Ok(None)
}

/// A native package binds the filament through its captured machine profile:
/// `execution.json` → `/machine/capture/config/extruder/filament_diameter`.
fn package_filament_diameter(dir: &Path) -> Result<Option<f64>> {
    let path = dir.join("execution.json");
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(&path).map_err(|e| fail("read_failed", e.to_string()))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| fail("invalid_document", e.to_string()))?;
    // Klipper config values are captured as strings ("1.75"); accept both.
    let raw = value.pointer("/machine/capture/config/extruder/filament_diameter");
    Ok(raw
        .and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        })
        .filter(|d| d.is_finite() && *d > 0.0))
}

fn resolve_source(path: &Path, options: &LiftOptions) -> Result<LiftedSource> {
    let (kind, gcode, sections) = if path.is_dir() {
        let gcode = path.join("native.gcode");
        if !gcode.is_file() {
            return Err(fail(
                "missing_input",
                format!("{} has no native.gcode; pass a package directory or a G-code file", path.display()),
            ));
        }
        let sections = options
            .sections
            .clone()
            .or_else(|| Some(path.join("sections.json")).filter(|p| p.is_file()));
        (SourceKind::NativePackage, gcode, sections)
    } else if path.is_file() {
        (SourceKind::Gcode, path.to_path_buf(), options.sections.clone())
    } else {
        return Err(fail("missing_input", format!("{} does not exist", path.display())));
    };
    let (filament_diameter_mm, filament_diameter_origin) =
        if let Some(d) = options.filament_diameter_mm {
            if !d.is_finite() || d <= 0.0 || d > 10.0 {
                return Err(fail("invalid_diameter", "Filament diameter must be in (0,10] mm."));
            }
            (d, "command line".to_owned())
        } else if let Some(d) = header_filament_diameter(&gcode)? {
            (d, "gcode header comment filament_diameter".to_owned())
        } else if let Some(d) = package_filament_diameter(path)? {
            (d, "execution.json /machine/capture/config/extruder/filament_diameter".to_owned())
        } else {
            return Err(fail(
                "unknown_filament_diameter",
                format!(
                    "{} declares no filament_diameter in a header comment and no package execution.json binds one; pass --filament-diameter",
                    gcode.display()
                ),
            ));
        };
    let gcode_sha256 = crate::evidence::digest(&gcode).map_err(|e| fail("read_failed", e.to_string()))?;
    Ok(LiftedSource {
        path: path.to_path_buf(),
        kind,
        gcode,
        gcode_sha256,
        filament_diameter_mm,
        filament_diameter_origin,
        sections,
    })
}

fn shoelace(ring: &[[f64; 2]]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut twice = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        twice += a[0] * b[1] - b[0] * a[1];
    }
    twice / 2.0
}

fn ring_from_value(ring: &Value, quantum: f64) -> Result<Vec<[f64; 2]>> {
    let points = ring
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("invalid_document", "section ring without points"))?;
    let mut out = Vec::with_capacity(points.len());
    for p in points {
        let x = p.get("x").and_then(Value::as_i64);
        let y = p.get("y").and_then(Value::as_i64);
        let (Some(x), Some(y)) = (x, y) else {
            return Err(fail("invalid_document", "section point without integer x/y ticks"));
        };
        out.push([x as f64 * quantum, y as f64 * quantum]);
    }
    Ok(out)
}

/// Reads the retained FS04 `sections.json` (schema written by
/// `planar::SectionedPlan`) into per-slab outlines keyed by the slab top Z,
/// which is the Z the native G-code deposits that stratum at.
pub fn read_sections(path: &Path, limits: &d::Limits) -> Result<BTreeMap<i64, Outline>> {
    let meta = fs::metadata(path).map_err(|e| fail("missing_input", e.to_string()))?;
    if meta.len() > limits.max_document_bytes {
        return Err(fail(
            "budget_exceeded",
            format!("{} exceeds the document byte budget", path.display()),
        ));
    }
    let bytes = fs::read(path).map_err(|e| fail("read_failed", e.to_string()))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|e| fail("invalid_document", e.to_string()))?;
    let objects = value
        .get("objects")
        .and_then(Value::as_array)
        .ok_or_else(|| fail("invalid_document", "sections.json without objects"))?;
    let mut outlines: BTreeMap<i64, Outline> = BTreeMap::new();
    for object in objects {
        for section in object.as_array().into_iter().flatten() {
            let polygons = section
                .get("polygons")
                .ok_or_else(|| fail("invalid_document", "layer section without polygons"))?;
            let quantum = polygons
                .get("quantum_mm")
                .and_then(Value::as_f64)
                .filter(|q| q.is_finite() && *q > 0.0)
                .ok_or_else(|| fail("invalid_document", "polygons without quantum_mm"))?;
            let slab = section
                .get("slab")
                .ok_or_else(|| fail("invalid_document", "layer section without slab"))?;
            let index = slab.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
            let top = slab
                .get("top")
                .and_then(Value::as_i64)
                .ok_or_else(|| fail("invalid_document", "slab without top ticks"))?;
            let z = top as f64 * quantum;
            let mut regions = Vec::new();
            let mut area = 0.0;
            for region in polygons.get("regions").and_then(Value::as_array).into_iter().flatten() {
                let outer = ring_from_value(
                    region.get("outer").ok_or_else(|| fail("invalid_document", "region without outer"))?,
                    quantum,
                )?;
                area += shoelace(&outer).abs();
                let mut holes = Vec::new();
                for hole in region.get("holes").and_then(Value::as_array).into_iter().flatten() {
                    let ring = ring_from_value(hole, quantum)?;
                    area -= shoelace(&ring).abs();
                    holes.push(ring);
                }
                regions.push(Region { outer, holes });
            }
            let entry = outlines.entry(z_key(z)).or_insert_with(|| Outline {
                slab_index: index,
                regions: Vec::new(),
                area_mm2: 0.0,
            });
            entry.regions.extend(regions);
            entry.area_mm2 += area;
        }
    }
    Ok(outlines)
}

/// Lifts a native package directory or a donor G-code file into per-layer,
/// per-role path statistics through the FS02 import route.
pub fn lift(path: &Path, options: &LiftOptions) -> Result<Lifted> {
    let source = resolve_source(path, options)?;
    let mut import = d::ImportOptions {
        arc_step_mm: ARC_STEP_MM,
        arc_chord_error_mm: ARC_CHORD_ERROR_MM,
        limits: options.limits.clone(),
        ..d::ImportOptions::default()
    };
    for tool in 0..8u32 {
        import
            .filament_diameter_mm
            .insert(tool, source.filament_diameter_mm);
    }
    let plan = d::import_gcode(&source.gcode, &import)?;
    let area = std::f64::consts::PI * source.filament_diameter_mm.powi(2) / 4.0;
    let mut by_z: BTreeMap<i64, Vec<Span>> = BTreeMap::new();
    let mut layer_markers = 0usize;
    let mut events_without_volume = 0usize;
    let mut last_layer = 0usize;
    for event in &plan.events {
        if event.layer != last_layer {
            layer_markers += event.layer.saturating_sub(last_layer);
            last_layer = event.layer;
        }
        if !matches!(event.kind, d::EventKind::Motion) || event.spans.is_empty() {
            continue;
        }
        let deposited = event.volumes.deposited_command_mm3;
        if deposited.is_none() && event.volumes.commanded_mm3.is_none() {
            if event.spans.iter().any(|s| s.volumes.commanded_mm3.is_none()) {
                events_without_volume += 1;
            }
            continue;
        }
        let role = canonical_role(event.donor_role.as_deref().unwrap_or("Unknown")).to_owned();
        for span in &event.spans {
            let Some(mm3) = span.volumes.deposited_command_mm3 else {
                continue;
            };
            if mm3 <= 0.0 {
                continue;
            }
            let z = span.end.0[2];
            by_z.entry(z_key(z)).or_default().push(Span {
                start: [span.start.0[0], span.start.0[1]],
                end: [span.end.0[0], span.end.0[1]],
                z_mm: z,
                role: role.clone(),
                width_mm: event.profile.width.as_ref().map(|w| w.value_mm),
                height_mm: event.profile.extrusion_height.as_ref().map(|h| h.value_mm),
                mm3,
                filament_mm: mm3 / area,
                source_line: event.source_line,
            });
        }
    }
    let outlines = match &source.sections {
        Some(path) => read_sections(path, &options.limits)?,
        None => BTreeMap::new(),
    };
    let mut keys: Vec<i64> = by_z.keys().copied().collect();
    for key in outlines.keys() {
        if !by_z.contains_key(key) {
            keys.push(*key);
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let mut layers = Vec::with_capacity(keys.len());
    let mut roles: BTreeMap<String, RoleStats> = BTreeMap::new();
    let mut total = RoleStats::default();
    let mut outlines = outlines;
    for (index, key) in keys.into_iter().enumerate() {
        let spans = by_z.remove(&key).unwrap_or_default();
        let mut layer_roles: BTreeMap<String, RoleStats> = BTreeMap::new();
        let mut layer_total = RoleStats::default();
        for span in &spans {
            layer_roles.entry(span.role.clone()).or_default().add(span);
            layer_total.add(span);
        }
        for (role, stats) in &layer_roles {
            roles.entry(role.clone()).or_default().merge(stats);
        }
        total.merge(&layer_total);
        layers.push(Layer {
            index,
            z_mm: key as f64 * Z_KEY_QUANTUM_MM,
            roles: layer_roles,
            total: layer_total,
            outline: outlines.remove(&key),
            spans,
        });
    }
    let mut diagnostics = Vec::new();
    if events_without_volume > 0 {
        diagnostics.push(format!(
            "{events_without_volume} extruding events carry no command volume (unknown E baseline or tool) and are not counted"
        ));
    }
    if plan.events.iter().any(|e| e.execution_uncertain) {
        diagnostics.push("opaque firmware macros precede some commands; nominal geometry after them is retained as commanded".into());
    }
    Ok(Lifted {
        source,
        layers,
        roles,
        total,
        layer_markers,
        events_without_volume,
        diagnostics,
    })
}

// ---------------------------------------------------------------------------
// Raster coverage (over/underfill)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct CoverageOptions {
    pub cell_um: f64,
}
impl Default for CoverageOptions {
    fn default() -> Self {
        Self {
            cell_um: DEFAULT_RASTER_CELL_UM,
        }
    }
}

/// Run-length rows of classified cells for an overlay: (row, first cell, one past last).
#[derive(Debug, Clone, Default, Serialize)]
pub struct CellRuns {
    pub runs: Vec<(usize, usize, usize)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Coverage {
    pub cell_mm: f64,
    pub origin_mm: [f64; 2],
    pub cells: [usize; 2],
    /// Raster estimate of the outline area (cells inside × cell²).
    pub boundary_area_mm2: f64,
    /// Shoelace area of the outline, for reference.
    pub outline_area_mm2: f64,
    pub covered_inside_mm2: f64,
    pub underfill_mm2: f64,
    pub overfill_mm2: f64,
    /// underfill / boundary area.
    pub underfill_fraction: f64,
    /// overfill / boundary area: a cell inside the boundary covered by n
    /// distinct paths counts n − 1 times, a covered cell outside the boundary
    /// n times (one path's own consecutive spans never overfill each other).
    pub overfill_fraction: f64,
    /// Distinct paths (chains of consecutive spans) stamped on the raster.
    pub paths_rasterised: usize,
    pub spans_rasterised: usize,
    pub spans_without_width: usize,
    #[serde(skip)]
    pub underfill_runs: CellRuns,
    #[serde(skip)]
    pub overfill_runs: CellRuns,
}

struct Raster {
    origin: [f64; 2],
    cell: f64,
    nx: usize,
    ny: usize,
    inside: Vec<u8>,
    count: Vec<u8>,
    /// Last path (chain of consecutive spans) that covered the cell, so one
    /// bead counts once per cell however many spans discretise it.
    stamp: Vec<u32>,
}
impl Raster {
    fn centre(&self, ix: usize, iy: usize) -> [f64; 2] {
        [
            self.origin[0] + (ix as f64 + 0.5) * self.cell,
            self.origin[1] + (iy as f64 + 0.5) * self.cell,
        ]
    }
    fn fill_ring_even_odd(&mut self, rings: &[&[[f64; 2]]]) {
        let mut crossings: Vec<f64> = Vec::new();
        for iy in 0..self.ny {
            let y = self.origin[1] + (iy as f64 + 0.5) * self.cell;
            crossings.clear();
            for ring in rings {
                let n = ring.len();
                if n < 3 {
                    continue;
                }
                for i in 0..n {
                    let a = ring[i];
                    let b = ring[(i + 1) % n];
                    if (a[1] <= y) == (b[1] <= y) {
                        continue;
                    }
                    let t = (y - a[1]) / (b[1] - a[1]);
                    crossings.push(a[0] + t * (b[0] - a[0]));
                }
            }
            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
            for pair in crossings.chunks_exact(2) {
                let x0 = ((pair[0] - self.origin[0]) / self.cell - 0.5).ceil().max(0.0) as usize;
                let x1 = ((pair[1] - self.origin[0]) / self.cell - 0.5).ceil().max(0.0) as usize;
                let x1 = x1.min(self.nx);
                for ix in x0..x1 {
                    self.inside[iy * self.nx + ix] ^= 1;
                }
            }
        }
    }
    /// Kuipers et al. 2020 Appendix C: the swept area of a segment is the
    /// rectangle plus a semicircle at its start; the other cap belongs to the
    /// next segment, and an open polyline's final segment keeps its end cap.
    /// The segments of one path union into that path's footprint; coverage
    /// multiplicity is counted across paths (a cell covered by three paths
    /// adds twice its area to overfill). Formula re-implemented in original
    /// Rust from the published paper (CAD 128, 2020, "Accuracy"/Appendix C);
    /// see RESEARCH.md §3.8.
    fn stamp_capsule(&mut self, path: u32, a: [f64; 2], b: [f64; 2], half: f64, end_cap: bool) {
        let min_x = a[0].min(b[0]) - half;
        let max_x = a[0].max(b[0]) + half;
        let min_y = a[1].min(b[1]) - half;
        let max_y = a[1].max(b[1]) + half;
        let ix0 = ((min_x - self.origin[0]) / self.cell).floor().max(0.0) as usize;
        let iy0 = ((min_y - self.origin[1]) / self.cell).floor().max(0.0) as usize;
        let ix1 = (((max_x - self.origin[0]) / self.cell).ceil().max(0.0) as usize).min(self.nx);
        let iy1 = (((max_y - self.origin[1]) / self.cell).ceil().max(0.0) as usize).min(self.ny);
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len2 = dx * dx + dy * dy;
        let half2 = half * half;
        for iy in iy0..iy1 {
            for ix in ix0..ix1 {
                let p = self.centre(ix, iy);
                let px = p[0] - a[0];
                let py = p[1] - a[1];
                let covered = if len2 > 0.0 {
                    let t = (px * dx + py * dy) / len2;
                    if (0.0..=1.0).contains(&t) {
                        let cx = px - t * dx;
                        let cy = py - t * dy;
                        cx * cx + cy * cy <= half2
                    } else if t < 0.0 {
                        px * px + py * py <= half2
                    } else {
                        end_cap && {
                            let ex = p[0] - b[0];
                            let ey = p[1] - b[1];
                            ex * ex + ey * ey <= half2
                        }
                    }
                } else {
                    px * px + py * py <= half2
                };
                if covered {
                    let i = iy * self.nx + ix;
                    if self.stamp[i] != path {
                        self.stamp[i] = path;
                        self.count[i] = self.count[i].saturating_add(1);
                    }
                }
            }
        }
    }
}

fn runs_of(raster: &Raster, classify: impl Fn(u8, u8) -> bool) -> CellRuns {
    let mut runs = Vec::new();
    for iy in 0..raster.ny {
        let mut start: Option<usize> = None;
        for ix in 0..raster.nx {
            let i = iy * raster.nx + ix;
            let hit = classify(raster.inside[i], raster.count[i]);
            match (hit, start) {
                (true, None) => start = Some(ix),
                (false, Some(s)) => {
                    runs.push((iy, s, ix));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            runs.push((iy, s, raster.nx));
        }
    }
    CellRuns { runs }
}

/// Over/underfill of one layer against its source outline on a raster.
/// Returns `Ok(None)` when the layer has no outline (donor G-code without a
/// matching sections file): the metric is then not computable, not zero.
pub fn coverage(layer: &Layer, options: &CoverageOptions) -> Result<Option<Coverage>> {
    let Some(outline) = &layer.outline else {
        return Ok(None);
    };
    if !options.cell_um.is_finite() || options.cell_um <= 0.0 {
        return Err(fail("invalid_raster", "Raster cell must be a positive size in µm."));
    }
    let cell = options.cell_um / 1000.0;
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    let mut include = |p: [f64; 2], pad: f64| {
        min[0] = min[0].min(p[0] - pad);
        min[1] = min[1].min(p[1] - pad);
        max[0] = max[0].max(p[0] + pad);
        max[1] = max[1].max(p[1] + pad);
    };
    for region in &outline.regions {
        for p in region.outer.iter().chain(region.holes.iter().flatten()) {
            include(*p, 0.0);
        }
    }
    let mut spans_without_width = 0usize;
    let mut widths = Vec::with_capacity(layer.spans.len());
    for span in &layer.spans {
        match span.footprint_width_mm() {
            Some(w) if w.is_finite() && w > 0.0 => {
                include(span.start, w / 2.0);
                include(span.end, w / 2.0);
                widths.push(Some(w));
            }
            _ => {
                spans_without_width += 1;
                widths.push(None);
            }
        }
    }
    if !min[0].is_finite() {
        return Ok(None);
    }
    let origin = [min[0] - cell, min[1] - cell];
    let nx = ((max[0] - origin[0]) / cell).ceil() as usize + 2;
    let ny = ((max[1] - origin[1]) / cell).ceil() as usize + 2;
    let cells = nx.checked_mul(ny).unwrap_or(usize::MAX);
    if cells > MAX_RASTER_CELLS {
        return Err(fail(
            "raster_too_large",
            format!(
                "layer {} needs {nx}×{ny} cells at {} µm (limit {MAX_RASTER_CELLS}); choose a coarser --raster-um",
                layer.index, options.cell_um
            ),
        ));
    }
    let mut raster = Raster {
        origin,
        cell,
        nx,
        ny,
        inside: vec![0; cells],
        count: vec![0; cells],
        stamp: vec![u32::MAX; cells],
    };
    let mut rings: Vec<&[[f64; 2]]> = Vec::new();
    for region in &outline.regions {
        rings.push(&region.outer);
        for hole in &region.holes {
            rings.push(hole);
        }
    }
    raster.fill_ring_even_odd(&rings);
    let mut rasterised = 0usize;
    let mut path_id = 0u32;
    for (i, span) in layer.spans.iter().enumerate() {
        let Some(w) = widths[i] else {
            path_id += 1;
            continue;
        };
        let continues = layer.spans.get(i + 1).is_some_and(|next| chains(span, next));
        raster.stamp_capsule(path_id, span.start, span.end, w / 2.0, !continues);
        rasterised += 1;
        if !continues {
            path_id += 1;
        }
    }
    let cell_area = cell * cell;
    let mut inside_cells = 0usize;
    let mut covered_inside = 0usize;
    let mut under = 0usize;
    let mut over = 0usize;
    for i in 0..cells {
        let inside = raster.inside[i] as usize;
        let count = raster.count[i] as usize;
        inside_cells += inside;
        if inside == 1 {
            if count == 0 {
                under += 1;
            } else {
                covered_inside += 1;
            }
        }
        over += count.saturating_sub(inside);
    }
    let boundary = inside_cells as f64 * cell_area;
    let underfill_runs = runs_of(&raster, |inside, count| inside == 1 && count == 0);
    let overfill_runs = runs_of(&raster, |inside, count| count as usize > inside as usize);
    Ok(Some(Coverage {
        cell_mm: cell,
        origin_mm: origin,
        cells: [nx, ny],
        boundary_area_mm2: boundary,
        outline_area_mm2: outline.area_mm2,
        covered_inside_mm2: covered_inside as f64 * cell_area,
        underfill_mm2: under as f64 * cell_area,
        overfill_mm2: over as f64 * cell_area,
        underfill_fraction: if boundary > 0.0 { under as f64 * cell_area / boundary } else { 0.0 },
        overfill_fraction: if boundary > 0.0 { over as f64 * cell_area / boundary } else { 0.0 },
        spans_rasterised: rasterised,
        paths_rasterised: path_id as usize,
        spans_without_width,
        underfill_runs,
        overfill_runs,
    }))
}

// ---------------------------------------------------------------------------
// A/B comparison
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RoleDelta {
    pub paths: i64,
    pub length_mm: f64,
    pub filament_mm: f64,
    pub mm3: f64,
    pub area_mm2: f64,
}
impl RoleDelta {
    fn between(a: &RoleStats, b: &RoleStats) -> Self {
        Self {
            paths: b.paths as i64 - a.paths as i64,
            length_mm: b.length_mm - a.length_mm,
            filament_mm: b.filament_mm - a.filament_mm,
            mm3: b.mm3 - a.mm3,
            area_mm2: b.area_mm2 - a.area_mm2,
        }
    }
    /// A difference is a changed path count or a length/volume change above
    /// what float re-summation of identical inputs can produce.
    pub fn is_zero(&self) -> bool {
        self.paths == 0 && self.length_mm.abs() <= 1e-6 && self.mm3.abs() <= 1e-9
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RolePair {
    pub a: RoleStats,
    pub b: RoleStats,
    pub delta: RoleDelta,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoverageSummary {
    pub underfill_fraction: f64,
    pub overfill_fraction: f64,
    pub boundary_area_mm2: f64,
}
impl From<&Coverage> for CoverageSummary {
    fn from(c: &Coverage) -> Self {
        Self {
            underfill_fraction: c.underfill_fraction,
            overfill_fraction: c.overfill_fraction,
            boundary_area_mm2: c.boundary_area_mm2,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Comparison {
    pub roles: BTreeMap<String, RolePair>,
    pub total: RolePair,
    pub differences: usize,
}
fn compare(a_roles: &BTreeMap<String, RoleStats>, a_total: &RoleStats, b_roles: &BTreeMap<String, RoleStats>, b_total: &RoleStats) -> Comparison {
    let mut names: Vec<&String> = a_roles.keys().chain(b_roles.keys()).collect();
    names.sort();
    names.dedup();
    let mut roles = BTreeMap::new();
    let mut differences = 0usize;
    for name in names {
        let a = a_roles.get(name).cloned().unwrap_or_default();
        let b = b_roles.get(name).cloned().unwrap_or_default();
        let delta = RoleDelta::between(&a, &b);
        if !delta.is_zero() {
            differences += 1;
        }
        roles.insert(name.clone(), RolePair { a, b, delta });
    }
    Comparison {
        roles,
        total: RolePair {
            a: a_total.clone(),
            b: b_total.clone(),
            delta: RoleDelta::between(a_total, b_total),
        },
        differences,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LayerComparison {
    pub index: usize,
    pub z_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub a_layer: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub b_layer: Option<usize>,
    pub roles: BTreeMap<String, RolePair>,
    pub total: RolePair,
    pub differences: usize,
    /// `null` when not computable (no outline on that side).
    pub coverage_a: Option<CoverageSummary>,
    pub coverage_b: Option<CoverageSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorstLayer {
    pub index: usize,
    pub z_mm: f64,
    pub abs_delta_mm3: f64,
    pub delta_paths: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiffReport {
    pub schema: &'static str,
    pub by: &'static str,
    pub a: LiftedSource,
    pub b: LiftedSource,
    pub whole_object: Comparison,
    pub layers: Vec<LayerComparison>,
    pub ranked_worst_layers: Vec<WorstLayer>,
    /// Per-layer role rows with a nonzero delta, plus a layer present on one
    /// side only counts each of its role rows.
    pub differences: usize,
    pub identical: bool,
    pub a_layers: usize,
    pub b_layers: usize,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DiffOptions {
    pub coverage: Option<CoverageOptions>,
    pub worst: usize,
}
impl Default for DiffOptions {
    fn default() -> Self {
        Self {
            coverage: None,
            worst: 10,
        }
    }
}

pub fn diff(a: &Lifted, b: &Lifted, options: &DiffOptions) -> Result<DiffReport> {
    let mut keys: Vec<i64> = a
        .layers
        .iter()
        .chain(b.layers.iter())
        .map(|l| z_key(l.z_mm))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let a_by: BTreeMap<i64, &Layer> = a.layers.iter().map(|l| (z_key(l.z_mm), l)).collect();
    let b_by: BTreeMap<i64, &Layer> = b.layers.iter().map(|l| (z_key(l.z_mm), l)).collect();
    let empty_roles = BTreeMap::new();
    let empty_total = RoleStats::default();
    let mut layers = Vec::with_capacity(keys.len());
    let mut differences = 0usize;
    let mut diagnostics = Vec::new();
    for (index, key) in keys.into_iter().enumerate() {
        let la = a_by.get(&key).copied();
        let lb = b_by.get(&key).copied();
        let (ar, at) = la.map_or((&empty_roles, &empty_total), |l| (&l.roles, &l.total));
        let (br, bt) = lb.map_or((&empty_roles, &empty_total), |l| (&l.roles, &l.total));
        let comparison = compare(ar, at, br, bt);
        differences += comparison.differences;
        let cov = |layer: Option<&Layer>| -> Result<Option<CoverageSummary>> {
            match (layer, &options.coverage) {
                (Some(l), Some(c)) => Ok(coverage(l, c)?.as_ref().map(CoverageSummary::from)),
                _ => Ok(None),
            }
        };
        let coverage_a = cov(la)?;
        let coverage_b = cov(lb)?;
        layers.push(LayerComparison {
            index,
            z_mm: key as f64 * Z_KEY_QUANTUM_MM,
            a_layer: la.map(|l| l.index),
            b_layer: lb.map(|l| l.index),
            roles: comparison.roles,
            total: comparison.total,
            differences: comparison.differences,
            coverage_a,
            coverage_b,
        });
    }
    let whole_object = compare(&a.roles, &a.total, &b.roles, &b.total);
    let mut ranked: Vec<WorstLayer> = layers
        .iter()
        .filter(|l| l.differences > 0)
        .map(|l| WorstLayer {
            index: l.index,
            z_mm: l.z_mm,
            abs_delta_mm3: l.total.delta.mm3.abs(),
            delta_paths: l.total.delta.paths,
        })
        .collect();
    ranked.sort_by(|p, q| {
        q.abs_delta_mm3
            .partial_cmp(&p.abs_delta_mm3)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| q.delta_paths.abs().cmp(&p.delta_paths.abs()))
    });
    ranked.truncate(options.worst);
    if a.layer_markers != b.layer_markers {
        diagnostics.push(format!(
            "donor layer markers differ: A {} vs B {}; layers are aligned by Z, not by marker",
            a.layer_markers, b.layer_markers
        ));
    }
    diagnostics.extend(a.diagnostics.iter().map(|d| format!("A: {d}")));
    diagnostics.extend(b.diagnostics.iter().map(|d| format!("B: {d}")));
    Ok(DiffReport {
        schema: "3dp/slice-diff/1",
        by: "layer",
        a: a.source.clone(),
        b: b.source.clone(),
        identical: differences == 0 && whole_object.differences == 0,
        whole_object,
        layers,
        ranked_worst_layers: ranked,
        differences,
        a_layers: a.layers.len(),
        b_layers: b.layers.len(),
        diagnostics,
    })
}

/// Plain-text table of the report, one row per (layer, role) with a delta,
/// preceded by the whole-object role table.
pub fn table(report: &DiffReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "A: {} ({})", report.a.path.display(), report.a.gcode_sha256);
    let _ = writeln!(out, "B: {} ({})", report.b.path.display(), report.b.gcode_sha256);
    let _ = writeln!(
        out,
        "{:<24} {:>8} {:>10} {:>10} {:>8} {:>10} {:>10} {:>7} {:>10} {:>10}",
        "role", "A paths", "A mm", "A mm3", "B paths", "B mm", "B mm3", "Δpaths", "Δmm", "Δmm3"
    );
    for (role, pair) in &report.whole_object.roles {
        let _ = writeln!(
            out,
            "{:<24} {:>8} {:>10.1} {:>10.3} {:>8} {:>10.1} {:>10.3} {:>+7} {:>+10.1} {:>+10.3}",
            role, pair.a.paths, pair.a.length_mm, pair.a.mm3, pair.b.paths, pair.b.length_mm, pair.b.mm3,
            pair.delta.paths, pair.delta.length_mm, pair.delta.mm3
        );
    }
    let t = &report.whole_object.total;
    let _ = writeln!(
        out,
        "{:<24} {:>8} {:>10.1} {:>10.3} {:>8} {:>10.1} {:>10.3} {:>+7} {:>+10.1} {:>+10.3}",
        "TOTAL", t.a.paths, t.a.length_mm, t.a.mm3, t.b.paths, t.b.length_mm, t.b.mm3,
        t.delta.paths, t.delta.length_mm, t.delta.mm3
    );
    let _ = writeln!(
        out,
        "layers A {} / B {}; per-layer role rows with a delta: {}; identical: {}",
        report.a_layers, report.b_layers, report.differences, report.identical
    );
    for layer in report.layers.iter().filter(|l| l.differences > 0) {
        for (role, pair) in layer.roles.iter().filter(|(_, p)| !p.delta.is_zero()) {
            let _ = writeln!(
                out,
                "layer {:>4} z {:>8.3}  {:<24} A {:>6}/{:>9.1} mm/{:>9.3} mm3  B {:>6}/{:>9.1} mm/{:>9.3} mm3  Δ {:>+5}/{:>+9.1}/{:>+9.3}",
                layer.index, layer.z_mm, role, pair.a.paths, pair.a.length_mm, pair.a.mm3,
                pair.b.paths, pair.b.length_mm, pair.b.mm3, pair.delta.paths, pair.delta.length_mm, pair.delta.mm3
            );
        }
    }
    for d in &report.diagnostics {
        let _ = writeln!(out, "note: {d}");
    }
    out
}

/// Parses a layer selection like `0,12,40-45` into sorted unique indices.
pub fn parse_layer_selection(text: &str) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((lo, hi)) = part.split_once('-') {
            let lo: usize = lo.trim().parse().map_err(|_| fail("invalid_selection", format!("bad range {part:?}")))?;
            let hi: usize = hi.trim().parse().map_err(|_| fail("invalid_selection", format!("bad range {part:?}")))?;
            if hi < lo {
                return Err(fail("invalid_selection", format!("range {part:?} is reversed")));
            }
            out.extend(lo..=hi);
        } else {
            out.push(part.parse().map_err(|_| fail("invalid_selection", format!("bad layer index {part:?}")))?);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(size: f64) -> Outline {
        Outline {
            slab_index: 0,
            regions: vec![Region {
                outer: vec![[0.0, 0.0], [size, 0.0], [size, size], [0.0, size]],
                holes: vec![],
            }],
            area_mm2: size * size,
        }
    }
    fn span(a: [f64; 2], b: [f64; 2], w: f64, role: &str) -> Span {
        let length = (b[0] - a[0]).hypot(b[1] - a[1]);
        Span {
            start: a,
            end: b,
            z_mm: 0.2,
            role: role.into(),
            width_mm: Some(w),
            height_mm: Some(0.2),
            mm3: length * w * 0.2,
            filament_mm: length * w * 0.2 / 2.405,
            source_line: None,
        }
    }
    fn layer(outline: Option<Outline>, spans: Vec<Span>) -> Layer {
        let mut roles: BTreeMap<String, RoleStats> = BTreeMap::new();
        let mut total = RoleStats::default();
        for s in &spans {
            roles.entry(s.role.clone()).or_default().add(s);
            total.add(s);
        }
        Layer {
            index: 0,
            z_mm: 0.2,
            roles,
            total,
            outline,
            spans,
        }
    }

    #[test]
    fn raster_boundary_area_matches_shoelace_within_cell_tolerance() {
        let l = layer(Some(square(2.0)), vec![]);
        let c = coverage(&l, &CoverageOptions { cell_um: 20.0 }).unwrap().unwrap();
        assert!((c.boundary_area_mm2 - 4.0).abs() < 0.02, "{}", c.boundary_area_mm2);
        assert_eq!(c.outline_area_mm2, 4.0);
        assert!((c.underfill_fraction - 1.0).abs() < 1e-9);
        assert_eq!(c.overfill_fraction, 0.0);
    }

    #[test]
    fn full_raster_cover_of_a_square_reports_no_underfill_and_no_overfill() {
        // Five horizontal 0.4 mm beads exactly tile a 2 × 2 mm square; the
        // beads run past the square by half a width on purpose to test that
        // the caps are what would produce overfill outside the boundary.
        let mut spans = Vec::new();
        for i in 0..5 {
            let y = 0.2 + 0.4 * i as f64;
            spans.push(span([0.0, y], [2.0, y], 0.4, "Bottom surface"));
        }
        let l = layer(Some(square(2.0)), spans);
        let c = coverage(&l, &CoverageOptions { cell_um: 20.0 }).unwrap().unwrap();
        assert!(c.underfill_fraction < 0.01, "underfill {}", c.underfill_fraction);
        // Start caps and the final end caps stick out by π(0.2)²/2 each side
        // of the square: ~0.63 mm² over a 4 mm² boundary.
        assert!(c.overfill_fraction > 0.10 && c.overfill_fraction < 0.20, "overfill {}", c.overfill_fraction);
        assert_eq!(c.spans_rasterised, 5);
    }

    #[test]
    fn half_cover_reports_half_underfill_and_double_cover_reports_overfill() {
        let mut spans = Vec::new();
        for i in 0..5 {
            let y = 0.2 + 0.4 * i as f64;
            spans.push(span([0.2, y], [1.0, y], 0.4, "Bottom surface"));
        }
        let l = layer(Some(square(2.0)), spans);
        let c = coverage(&l, &CoverageOptions { cell_um: 10.0 }).unwrap().unwrap();
        assert!((c.underfill_fraction - 0.5).abs() < 0.06, "underfill {}", c.underfill_fraction);
        let mut twice = l.spans.clone();
        twice.extend(l.spans.iter().cloned());
        let l2 = layer(Some(square(2.0)), twice);
        let c2 = coverage(&l2, &CoverageOptions { cell_um: 10.0 }).unwrap().unwrap();
        assert!(c2.overfill_fraction > c.overfill_fraction + 0.4, "double cover {} vs {}", c2.overfill_fraction, c.overfill_fraction);
    }

    #[test]
    fn one_bead_discretised_into_many_spans_does_not_overfill_itself() {
        let mut one = Vec::new();
        for i in 0..20 {
            let x0 = 0.1 * i as f64;
            one.push(span([x0, 1.0], [x0 + 0.1, 1.0], 0.4, "Bottom surface"));
        }
        let whole = vec![span([0.0, 1.0], [2.0, 1.0], 0.4, "Bottom surface")];
        let a = coverage(&layer(Some(square(2.0)), one), &CoverageOptions { cell_um: 10.0 }).unwrap().unwrap();
        let b = coverage(&layer(Some(square(2.0)), whole), &CoverageOptions { cell_um: 10.0 }).unwrap().unwrap();
        assert_eq!(a.paths_rasterised, 1);
        assert_eq!(b.paths_rasterised, 1);
        assert!((a.overfill_fraction - b.overfill_fraction).abs() < 1e-3, "{} vs {}", a.overfill_fraction, b.overfill_fraction);
        assert!((a.underfill_fraction - b.underfill_fraction).abs() < 1e-3);
        // Two distinct beads on the same line do overfill each other.
        let mut two = vec![span([0.0, 1.0], [2.0, 1.0], 0.4, "Bottom surface")];
        two.push(span([2.0, 1.5], [0.0, 1.5], 0.4, "Bottom surface"));
        two.push(span([0.0, 1.0], [2.0, 1.0], 0.4, "Bottom surface"));
        let c = coverage(&layer(Some(square(2.0)), two), &CoverageOptions { cell_um: 10.0 }).unwrap().unwrap();
        assert_eq!(c.paths_rasterised, 3);
        assert!(c.overfill_fraction > b.overfill_fraction + 0.15, "{} vs {}", c.overfill_fraction, b.overfill_fraction);
    }

    #[test]
    fn a_hole_is_outside_the_boundary() {
        let outline = Outline {
            slab_index: 0,
            regions: vec![Region {
                outer: vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]],
                holes: vec![vec![[0.5, 0.5], [0.5, 1.5], [1.5, 1.5], [1.5, 0.5]]],
            }],
            area_mm2: 3.0,
        };
        let l = layer(Some(outline), vec![]);
        let c = coverage(&l, &CoverageOptions { cell_um: 10.0 }).unwrap().unwrap();
        assert!((c.boundary_area_mm2 - 3.0).abs() < 0.03, "{}", c.boundary_area_mm2);
    }

    #[test]
    fn coverage_is_not_computable_without_an_outline() {
        let l = layer(None, vec![span([0.0, 0.0], [1.0, 0.0], 0.4, "Outer wall")]);
        assert!(coverage(&l, &CoverageOptions::default()).unwrap().is_none());
    }

    #[test]
    fn layer_selection_parses_ranges_and_dedups() {
        assert_eq!(parse_layer_selection("0,12,40-42,12").unwrap(), vec![0, 12, 40, 41, 42]);
        assert!(parse_layer_selection("5-3").is_err());
        assert!(parse_layer_selection("x").is_err());
    }

    #[test]
    fn role_names_collapse_prusa_onto_qidi() {
        assert_eq!(canonical_role("External perimeter"), "Outer wall");
        assert_eq!(canonical_role("Bridge infill"), "Bridge");
        assert_eq!(canonical_role("Bridge"), "Bridge");
        assert_eq!(canonical_role("Floating vertical shell"), "Floating vertical shell");
    }
}
