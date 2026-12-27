//! Bounded audit of deposited model and support bead connectivity.

mod walls;

use crate::evidence::digest;
use crate::toolpaths::{Parser, is_model_role};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Policy {
    max_wall_departure_widths: f64,
    z_tolerance_mm: f64,
    max_support_gap_mm: f64,
    max_bead_width_mm: f64,
    max_bead_height_mm: f64,
    cell_mm: f64,
    segment_step_mm: f64,
    arc_chord_error_mm: f64,
    max_lines: usize,
    max_segments: usize,
    max_layer_segments: usize,
    max_retained_segments: usize,
    max_cells_per_segment: usize,
    max_index_entries: usize,
    max_comparisons: usize,
    max_findings: usize,
    timeout_s: u64,
}

#[derive(Clone, Debug)]
struct Bead {
    a: [f64; 2],
    b: [f64; 2],
    r: f64,
    h: f64,
    z: f64,
    line: usize,
    layer: usize,
    role: String,
    support: bool,
    component: usize,
    rooted: bool,
}

fn point_distance2(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 {
        0.0
    } else {
        ((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length
    }
    .clamp(0.0, 1.0);
    (p[0] - a[0] - t * dx).powi(2) + (p[1] - a[1] - t * dy).powi(2)
}

fn cross(p: [f64; 2], q: [f64; 2], r: [f64; 2]) -> f64 {
    (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
}

pub fn distance2(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> f64 {
    if (0..2).all(|axis| {
        a[axis].min(b[axis]).max(c[axis].min(d[axis]))
            <= a[axis].max(b[axis]).min(c[axis].max(d[axis]))
    }) && cross(a, b, c) * cross(a, b, d) <= 0.0
        && cross(c, d, a) * cross(c, d, b) <= 0.0
    {
        return 0.0;
    }
    point_distance2(a, c, d)
        .min(point_distance2(b, c, d))
        .min(point_distance2(c, a, b))
        .min(point_distance2(d, a, b))
}

struct Index {
    cell: f64,
    max_cells: usize,
    cells: HashMap<(i64, i64), Vec<usize>>,
    items: Vec<Bead>,
    entries: usize,
}

impl Index {
    fn new(p: &Policy) -> Self {
        Self {
            cell: p.cell_mm,
            max_cells: p.max_cells_per_segment,
            cells: HashMap::new(),
            items: Vec::new(),
            entries: 0,
        }
    }

    fn keys(&self, bead: &Bead) -> Result<Vec<(i64, i64)>, String> {
        let lo = ((bead.a[0].min(bead.b[0]) - bead.r) / self.cell).floor() as i64;
        let hi = ((bead.a[0].max(bead.b[0]) + bead.r) / self.cell).floor() as i64;
        if (hi as i128 - lo as i128 + 1) > self.max_cells as i128 {
            return Err("Single path spatial-index budget exceeded".to_owned());
        }
        let dx = bead.b[0] - bead.a[0];
        let dy = bead.b[1] - bead.a[1];
        let mut result = Vec::new();
        for x in lo..=hi {
            let (y0, y1) = if dx != 0.0 {
                let t0 = (x as f64 * self.cell - bead.r - bead.a[0]) / dx;
                let t1 = ((x as f64 + 1.0) * self.cell + bead.r - bead.a[0]) / dx;
                let low = t0.min(t1);
                let high = t0.max(t1);
                let first = bead.a[1] + dy * low.max(0.0);
                let last = bead.a[1] + dy * high.min(1.0);
                (first.min(last), first.max(last))
            } else {
                (bead.a[1].min(bead.b[1]), bead.a[1].max(bead.b[1]))
            };
            let low = ((y0 - bead.r) / self.cell).floor() as i64;
            let high = ((y1 + bead.r) / self.cell).floor() as i64;
            if result.len() as i128 + high as i128 - low as i128 + 1 > self.max_cells as i128 {
                return Err("Single path spatial-index budget exceeded".to_owned());
            }
            for y in low..=high {
                result.push((x, y));
            }
        }
        Ok(result)
    }

    fn nearby(&self, bead: &Bead) -> Result<Vec<usize>, String> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        for key in self.keys(bead)? {
            if let Some(items) = self.cells.get(&key) {
                for &i in items {
                    if seen.insert(i) {
                        result.push(i);
                    }
                }
            }
        }
        Ok(result)
    }

    fn add(&mut self, bead: Bead) -> Result<(), String> {
        let keys = self.keys(&bead)?;
        let i = self.items.len();
        self.items.push(bead);
        for key in keys {
            self.cells.entry(key).or_default().push(i);
            self.entries += 1;
        }
        Ok(())
    }
}

fn root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    i
}

fn round5(value: f64) -> f64 {
    (value * 100_000.0).round_ties_even() / 100_000.0
}

struct Audit {
    p: Policy,
    gap: f64,
    bottom_gap: f64,
    history: VecDeque<(f64, Index)>,
    retain_all: bool,
    deadline: Instant,
    comparisons: usize,
    segments: usize,
    layers: usize,
    model_segments: usize,
    findings: Vec<Value>,
    finding_count: usize,
    wall_findings: usize,
    max_wall_departure: f64,
    issues: Vec<String>,
    last_layer: usize,
    peak_retained_segments: usize,
    peak_index_entries: usize,
    anchor_witnesses: usize,
    support_witnesses: usize,
    minimum_overlap: Option<f64>,
    maximum_bridge_path: f64,
    bridge_paths: usize,
}

impl Audit {
    fn new(p: Policy, gap: f64, bottom_gap: f64) -> Self {
        let deadline = Instant::now() + Duration::from_secs(p.timeout_s);
        Self {
            p,
            gap,
            bottom_gap,
            history: VecDeque::new(),
            retain_all: false,
            deadline,
            comparisons: 0,
            segments: 0,
            layers: 0,
            model_segments: 0,
            findings: Vec::new(),
            finding_count: 0,
            wall_findings: 0,
            max_wall_departure: 0.0,
            issues: Vec::new(),
            last_layer: 0,
            peak_retained_segments: 0,
            peak_index_entries: 0,
            anchor_witnesses: 0,
            support_witnesses: 0,
            minimum_overlap: None,
            maximum_bridge_path: 0.0,
            bridge_paths: 0,
        }
    }
    fn check_budget(&self) -> Result<(), String> {
        if Instant::now() > self.deadline {
            return Err("Audit time budget exceeded".to_owned());
        }
        if self.comparisons > self.p.max_comparisons {
            return Err("Intersection budget exceeded".to_owned());
        }
        if self.segments > self.p.max_segments {
            return Err("Segment budget exceeded".to_owned());
        }
        Ok(())
    }
    fn overlaps(&mut self, a: &Bead, b: &Bead) -> Result<bool, String> {
        self.comparisons += 1;
        if self.comparisons.is_multiple_of(4096) {
            self.check_budget()?;
        }
        let radius = self.contact_radius(a, b);
        Ok(distance2(a.a, a.b, b.a, b.b) <= radius * radius)
    }
    fn witness(&mut self, bead: &Bead, old: &Bead) {
        self.anchor_witnesses += 1;
        if old.support && !bead.support {
            self.support_witnesses += 1;
        }
        let overlap = (bead.r + old.r - distance2(bead.a, bead.b, old.a, old.b).sqrt()).max(0.0);
        self.minimum_overlap = Some(
            self.minimum_overlap
                .map_or(overlap, |value| value.min(overlap)),
        );
    }
    fn foundation(
        &mut self,
        bead: &Bead,
        current: &Index,
        parents: &mut [usize],
        rooted: &[bool],
    ) -> Result<(bool, bool), String> {
        let bottom = bead.z - bead.h;
        if bottom.abs() <= self.p.z_tolerance_mm {
            return Ok((true, false));
        }
        let mut inherited = false;
        for n in (0..self.history.len()).rev() {
            let candidates = self.history[n].1.nearby(bead)?;
            for i in candidates {
                let old = self.history[n].1.items[i].clone();
                if self.foundation_contact(bead, &old)? {
                    if old.rooted {
                        self.witness(bead, &old);
                        return Ok((true, inherited));
                    }
                    inherited = true;
                }
            }
        }
        for i in current.nearby(bead)? {
            let old = &current.items[i];
            if self.foundation_contact(bead, old)? {
                if rooted[root(parents, old.component)] {
                    self.witness(bead, old);
                    return Ok((true, inherited));
                }
                inherited = true;
            }
        }
        Ok((false, inherited))
    }
    fn foundation_contact(&mut self, bead: &Bead, old: &Bead) -> Result<bool, String> {
        Ok(self.within_contact_height(bead, old) && self.overlaps(bead, old)?)
    }
    fn contact_radius(&self, a: &Bead, b: &Bead) -> f64 {
        (a.r + b.r - 2.0 * self.p.arc_chord_error_mm).max(0.0)
    }
    fn within_contact_height(&self, bead: &Bead, old: &Bead) -> bool {
        let release = if old.support && !bead.support {
            self.gap
        } else if bead.support && !old.support {
            self.bottom_gap
        } else {
            0.0
        };
        let allowed = ((release - 1e-9) / bead.h).ceil() * bead.h;
        old.z < bead.z - self.p.z_tolerance_mm
            && bead.z - bead.h - old.z <= allowed + self.p.z_tolerance_mm
    }
    fn layer(&mut self, mut beads: Vec<Bead>) -> Result<(), String> {
        if beads.is_empty() {
            return Ok(());
        }
        self.check_budget()?;
        let zmin = beads.iter().map(|b| b.z).fold(f64::INFINITY, f64::min);
        let zmax = beads.iter().map(|b| b.z).fold(f64::NEG_INFINITY, f64::max);
        let retain =
            2.0 * self.p.max_bead_height_mm + self.gap.max(self.bottom_gap) + self.p.z_tolerance_mm;
        while !self.retain_all
            && self
                .history
                .front()
                .is_some_and(|(z, _)| *z < zmin - retain)
        {
            self.history.pop_front();
        }
        let retained = beads.len()
            + self
                .history
                .iter()
                .map(|(_, idx)| idx.items.len())
                .sum::<usize>();
        self.peak_retained_segments = self.peak_retained_segments.max(retained);
        if retained > self.p.max_retained_segments {
            return Err("Retained-layer memory budget exceeded".to_owned());
        }
        let history_entries = self
            .history
            .iter()
            .map(|(_, idx)| idx.entries)
            .sum::<usize>();
        let mut current = Index::new(&self.p);
        let mut parents = Vec::new();
        let mut rooted = Vec::new();
        let mut predecessor = Vec::new();
        for (number, bead) in beads.iter_mut().enumerate() {
            if number.is_multiple_of(256) {
                self.check_budget()?;
            }
            if bead.role.to_ascii_lowercase().contains("bridge") {
                self.bridge_paths += 1;
                self.maximum_bridge_path = self
                    .maximum_bridge_path
                    .max((distance2(bead.a, bead.a, bead.b, bead.b)).sqrt());
            }
            if !bead.support {
                self.model_segments += 1;
            }
            let i = parents.len();
            parents.push(i);
            rooted.push(false);
            predecessor.push(false);
            bead.component = i;
            for j in current.nearby(bead)? {
                let other = &current.items[j];
                let ri = root(&mut parents, i);
                let rj = root(&mut parents, j);
                if ri == rj || (bead.z - other.z).abs() > 1e-6 {
                    continue;
                }
                if self.overlaps(bead, other)? {
                    parents[ri] = rj;
                    rooted[rj] = rooted[ri] || rooted[rj];
                    predecessor[rj] = predecessor[ri] || predecessor[rj];
                }
            }
            let ri = root(&mut parents, i);
            if !rooted[ri] {
                let (anchored, inherited) =
                    self.foundation(bead, &current, &mut parents, &rooted)?;
                rooted[ri] = anchored;
                predecessor[ri] |= inherited;
            }
            current.add(bead.clone())?;
            let entries = history_entries + current.entries;
            self.peak_index_entries = self.peak_index_entries.max(entries);
            if entries > self.p.max_index_entries {
                return Err("Spatial-index memory budget exceeded".to_owned());
            }
        }
        let mut floating = Vec::<Finding>::new();
        let mut floating_positions = HashMap::<usize, usize>::new();
        for (i, b) in current.items.iter_mut().enumerate() {
            let r = root(&mut parents, i);
            b.rooted = rooted[r];
            if rooted[r] || predecessor[r] {
                continue;
            }
            let position = *floating_positions.entry(r).or_insert_with(|| {
                floating.push(Finding::new(b));
                floating.len() - 1
            });
            floating[position].extend(b);
        }
        self.finding_count += floating.len();
        for f in floating {
            if self.findings.len() >= self.p.max_findings {
                break;
            }
            self.findings.push(f.value());
        }
        self.check_walls(&current)?;
        self.history.push_back((zmax, current));
        self.check_budget()?;
        self.layers += 1;
        self.last_layer = self
            .last_layer
            .max(beads.iter().map(|b| b.layer).max().unwrap_or(0));
        Ok(())
    }
}

struct Finding {
    layer: usize,
    z: f64,
    first_line: usize,
    last_line: usize,
    bounds: [f64; 4],
    roles: BTreeSet<String>,
    support_only: bool,
}
impl Finding {
    fn new(b: &Bead) -> Self {
        Self {
            layer: b.layer,
            z: b.z,
            first_line: b.line,
            last_line: b.line,
            bounds: [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            roles: BTreeSet::new(),
            support_only: true,
        }
    }
    fn extend(&mut self, b: &Bead) {
        self.first_line = self.first_line.min(b.line);
        self.last_line = self.last_line.max(b.line);
        self.roles.insert(b.role.clone());
        self.support_only &= b.support;
        for axis in 0..2 {
            self.bounds[axis] = self.bounds[axis].min(b.a[axis] - b.r).min(b.b[axis] - b.r);
            self.bounds[axis + 2] = self.bounds[axis + 2]
                .max(b.a[axis] + b.r)
                .max(b.b[axis] + b.r);
        }
    }
    fn value(self) -> Value {
        json!({"layer":self.layer,"z_mm":round5(self.z),"first_line":self.first_line,
        "last_line":self.last_line,"xy_bounds_mm":self.bounds.map(round5),"roles":self.roles,
        "kind":if self.support_only {"airborne_support"}else{"unsupported_model"}})
    }
}

fn lines(path: &Path) -> Result<impl Iterator<Item = Result<String, String>>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    Ok(BufReader::new(file).split(b'\n').map(|result| {
        result
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .map_err(|e| e.to_string())
    }))
}

pub fn audit(gcode: &Path, implementation: &Path, policy_path: &Path) -> Result<Value, String> {
    let policy_bytes = fs::read_to_string(policy_path).map_err(|e| e.to_string())?;
    let table: toml::Value = toml::from_str(&policy_bytes).map_err(|e| e.to_string())?;
    let p: Policy = table
        .get("model_island_audit")
        .ok_or("Missing model island audit policy")?
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| e.to_string())?;
    if !p.max_wall_departure_widths.is_finite() || p.max_wall_departure_widths <= 0.0 {
        return Err("Expected a positive wall departure threshold".into());
    }
    let implementation_sha = digest(implementation).map_err(|e| e.to_string())?;
    let policy_sha = digest(policy_path).map_err(|e| e.to_string())?;
    let before = digest(gcode).map_err(|e| e.to_string())?;
    let setting=Regex::new(r"^;\s*(support_top_z_distance|support_bottom_z_distance|support_material_contact_distance|support_material_bottom_contact_distance)\s*=\s*([^\r\n]+)\s*$").unwrap();
    let mut settings = HashMap::<String, f64>::new();
    let mut settings_issues = Vec::new();
    // Detect regional/sequential deposition before discarding any old foundation.
    // Such files retain their chronological history within the same memory limits.
    let scan_deadline = Instant::now() + Duration::from_secs(p.timeout_s);
    let mut scan = Parser::new(p.segment_step_mm, p.arc_chord_error_mm, p.max_lines)?;
    let mut scan_peak = f64::NEG_INFINITY;
    let mut descending = false;
    let mut scan_segments = 0usize;
    for (n, line) in lines(gcode)?.enumerate() {
        let line = line?;
        if n + 1 > p.max_lines {
            settings_issues.push("G-code line budget exceeded".to_owned());
            break;
        }
        if line.chars().count() > 16384 {
            settings_issues.push("G-code line exceeds 16 KiB".to_owned());
            break;
        }
        if Instant::now() > scan_deadline {
            return Err("Foundation pre-scan time budget exceeded".to_owned());
        }
        for segment in scan.consume(n + 1, &line)? {
            scan_segments += 1;
            if scan_segments > p.max_segments {
                return Err("Foundation pre-scan segment budget exceeded".to_owned());
            }
            if is_model_role(&segment.role)
                || matches!(
                    segment.role.as_str(),
                    "Support" | "Support interface" | "Support transition"
                )
            {
                descending |= segment.end[2] < scan_peak - 1e-6;
                scan_peak = scan_peak.max(segment.end[2]);
            }
        }
        if let Some(c) = setting.captures(line.trim_end()) {
            let key = c[1].to_owned();
            let value = c[2].parse::<f64>();
            if let Ok(value) = value
                && value.is_finite()
                && value >= 0.0
                && settings.get(&key).is_none_or(|prior| *prior == value)
            {
                settings.insert(key, value);
            } else {
                settings_issues.push("Invalid or conflicting support gap declaration".to_owned());
            }
        }
    }
    let gaps = [
        "support_top_z_distance",
        "support_material_contact_distance",
    ]
    .iter()
    .filter_map(|key| settings.get(*key).copied())
    .collect::<Vec<_>>();
    if gaps.len() == 2 && gaps[0] != gaps[1] {
        settings_issues.push("Conflicting support gap declarations".to_owned());
    }
    let gap = gaps.iter().copied().fold(0.0, f64::max);
    let bottom_gaps = [
        "support_bottom_z_distance",
        "support_material_bottom_contact_distance",
    ]
    .iter()
    .filter_map(|key| {
        settings.get(*key).map(|v| {
            if *key == "support_material_bottom_contact_distance" && *v == 0.0 {
                gap
            } else {
                *v
            }
        })
    })
    .collect::<Vec<_>>();
    if bottom_gaps.len() == 2 && bottom_gaps[0] != bottom_gaps[1] {
        settings_issues.push("Conflicting bottom support gap declarations".to_owned());
    }
    let bottom_gap = bottom_gaps.iter().copied().fold(0.0, f64::max);
    if gap > p.max_support_gap_mm {
        settings_issues.push("Declared support gap exceeds audit policy".to_owned());
    }
    if bottom_gap > p.max_support_gap_mm {
        settings_issues.push("Declared bottom support gap exceeds audit policy".to_owned());
    }
    let mut engine = Audit::new(
        p.clone(),
        gap.min(p.max_support_gap_mm),
        bottom_gap.min(p.max_support_gap_mm),
    );
    engine.retain_all = descending;
    let mut parser = Parser::new(p.segment_step_mm, p.arc_chord_error_mm, p.max_lines)?;
    let mut beads = Vec::new();
    let mut layer = None;
    let mut saw_support = false;
    let processing = (|| -> Result<(), String> {
        for (n, line) in lines(gcode)?.enumerate() {
            let line = line?;
            for s in parser.consume(n + 1, &line)? {
                let support = matches!(
                    s.role.as_str(),
                    "Support" | "Support interface" | "Support transition"
                );
                if !support && !is_model_role(&s.role) {
                    continue;
                }
                if s.layer == 0 {
                    return Err("Deposition lacks a layer marker".to_owned());
                }
                if layer != Some(s.layer) {
                    engine.layer(std::mem::take(&mut beads))?;
                    layer = Some(s.layer);
                }
                let w = s
                    .width_mm
                    .ok_or("Deposition lacks explicit bead width or height")?;
                let h = s
                    .height_mm
                    .ok_or("Deposition lacks explicit bead width or height")?;
                if w > p.max_bead_width_mm || h > p.max_bead_height_mm {
                    return Err("Bead dimensions exceed audit policy".to_owned());
                }
                if (s.start[2] - s.end[2]).abs() > 1e-6 {
                    return Err("Nonplanar deposition is not supported by this audit".to_owned());
                }
                saw_support |= support;
                beads.push(Bead {
                    a: [s.start[0], s.start[1]],
                    b: [s.end[0], s.end[1]],
                    r: w / 2.0,
                    h,
                    z: s.end[2],
                    line: s.line,
                    layer: s.layer,
                    role: s.role,
                    support,
                    component: 0,
                    rooted: false,
                });
                engine.segments += 1;
                if beads.len() > p.max_layer_segments {
                    return Err("Layer segment budget exceeded".to_owned());
                }
                if engine.segments.is_multiple_of(1024) {
                    engine.check_budget()?;
                }
            }
        }
        engine.layer(beads)?;
        Ok(())
    })();
    if let Err(error) = processing {
        engine.issues.push(error);
    }
    let mut issues = settings_issues;
    issues.extend(engine.issues);
    for issue in &parser.issues {
        issues.push(format!(
            "line {}: {}",
            issue["line"],
            issue["reason"].as_str().unwrap_or("")
        ));
    }
    if saw_support && gaps.is_empty() {
        issues.push("Support paths lack a declared top release gap".to_owned());
    }
    if engine.model_segments == 0 {
        issues.push("No auditable model deposition".to_owned());
    }
    if digest(gcode).map_err(|e| e.to_string())? != before {
        issues.push("G-code changed during analysis".to_owned());
    }
    if digest(implementation).map_err(|e| e.to_string())? != implementation_sha
        || digest(policy_path).map_err(|e| e.to_string())? != policy_sha
    {
        issues.push("Audit implementation or policy changed during analysis".to_owned());
    }
    let complete = issues.is_empty() && parser.issue_count == 0;
    let total = engine.finding_count + engine.wall_findings;
    let status = if total > 0 {
        "failed"
    } else if complete {
        "pass"
    } else {
        "unchecked"
    };
    let found = engine.findings.len();
    Ok(
        json!({"schema":"3dp/model-island-audit/1","status":status,"complete":complete,
        "gcode":{"path":gcode.canonicalize().map_err(|e|e.to_string())?,"sha256":before},
        "implementation_sha256":implementation_sha,"parser_sha256":implementation_sha,"policy_sha256":policy_sha,
        "policy":p,"declared_support_gap_mm":if gaps.is_empty(){None}else{Some(gap)},
        "declared_bottom_support_gap_mm":if bottom_gaps.is_empty(){None}else{Some(bottom_gap)},
        "retained_history_mode":if descending {"chronological_full"} else {"monotone_window"},
        "layers_checked":engine.layers,"model_segments":engine.model_segments,"last_layer_checked":engine.last_layer,
        "work":{"segments":engine.segments,"comparisons":engine.comparisons,"peak_retained_segments":engine.peak_retained_segments,"peak_index_entries":engine.peak_index_entries},
        "contact_geometry":{"anchor_witnesses":engine.anchor_witnesses,"support_to_model_witnesses":engine.support_witnesses,
            "minimum_witness_overlap_mm":engine.minimum_overlap,
            "scope":"Radial overlap at one grounding witness per component; not total contact area or bond strength."},
        "bridge_geometry":{"paths":engine.bridge_paths,"longest_path_mm":engine.maximum_bridge_path,
            "scope":"Longest slicer-labelled straight bridge path (arc chords counted individually); not free-span strength."},
        "physical_risks":{"support_stability":"unmeasured","severability":"unmeasured","removal_access":"unreviewed"},
        "unsupported_component_count":engine.finding_count,"findings":engine.findings,"findings_truncated":total>found,
        "finding_count":total,"unsupported_wall_count":engine.wall_findings,
        "wall_geometry":{"max_departure_mm":round5(engine.max_wall_departure),"scope":"Sampled wall departure from the line between bearings or from a single bearing. Straight spans require separate bridge review."},
        "issues":issues,"parser_issue_count":parser.issue_count,
        "scope":"Nominal bead connectivity from model and support components to rooted preceding material or bed. A pass does not prove overhang/bridge strength, support stability, collision clearance or removability. Unrooted descendants remain unrooted; findings name earliest unsupported starts."}),
    )
}

pub fn gate_row(report: &Value) -> Value {
    let status = report["status"].as_str().unwrap_or("unchecked");
    let ok = status == "pass" && report["complete"] == true;
    let mut detail = format!(
        "{}: {} model/support components without a rooted foundation; {} layers checked",
        status, report["unsupported_component_count"], report["layers_checked"]
    );
    if let Some(count) = report["unsupported_wall_count"].as_u64() {
        detail.push_str(&format!("; {count} unsupported wall runs"));
    }
    if let Some(f) = report["findings"]
        .as_array()
        .and_then(|items| items.first())
    {
        detail.push_str(&format!(
            "; first at layer {}, Z {} mm, G-code line {}",
            f["layer"], f["z_mm"], f["first_line"]
        ));
    }
    if let Some(f) = report["findings"]
        .as_array()
        .and_then(|items| items.iter().find(|f| f["kind"] == "unsupported_wall"))
    {
        detail.push_str(&format!(
            "; wall departure {} mm exceeds {} mm at line {}",
            f["departure_mm"], f["limit_mm"], f["tip_line"]
        ));
    }
    if let Some(issue) = report["issues"].as_array().and_then(|items| items.first()) {
        detail.push_str(&format!("; {}", issue.as_str().unwrap_or("")));
    }
    json!({"id":"model_island_foundations","ok":ok,"detail":detail})
}

pub fn slicer_warnings(log_path: &Path, summary_warning: &str) -> Result<Value, String> {
    let available = log_path.is_file();
    let mut findings = Vec::new();
    let mut count = 0;
    let mut support_count = 0;
    if available {
        for (n, line) in lines(log_path)?.enumerate() {
            let line = line?;
            let lower = line.to_ascii_lowercase();
            if !lower.contains("[warning]") {
                continue;
            }
            count += 1;
            let relevant = [
                "influence area could not be increased",
                "floating regions",
                "floating cantilever",
                "support generation failed",
            ]
            .iter()
            .any(|phrase| lower.contains(phrase));
            if relevant {
                support_count += 1;
            }
            if findings.len() < 200 {
                let message = line
                    .splitn(4, ']')
                    .last()
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(1000)
                    .collect::<String>();
                findings.push(json!({"line":n+1,"message":message,"support_related":relevant}));
            }
        }
    }
    let truncated = count > findings.len();
    Ok(
        json!({"summary_warning":summary_warning,"log_available":available,"log_warning_count":count,
        "support_warning_count":support_count,"log_warnings":findings,"truncated":truncated}),
    )
}
