//! Native eventtime and file-progress alignment for retrospective simulation.
//! File position is queued/read progress, never measured nozzle motion.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::evidence::artifact;
use crate::sim_engine::process::{ProcessMove, TimedMove};
use crate::sim_engine::{
    input,
    run::{self, OutputOptions, SimOptions},
};
use crate::simulation::SimFailure;

use super::journal::JournalLines;
use super::store::{Store, read, resolve_ref, stamp, write};
use super::{CaptureError, Result};

#[derive(Clone, Debug)]
pub struct ReplayRow {
    pub time_s: f64,
    pub values: Value,
    pub state: Value,
    pub layer: Value,
    pub session: Value,
    pub seq: Value,
}

#[derive(Clone, Copy, Debug)]
pub struct Anchor {
    pub byte: usize,
    pub time_s: f64,
}

#[derive(Clone, Debug)]
pub struct ReplayAlignedMove {
    pub move_data: ProcessMove,
    pub started_s: f64,
    pub duration_s: f64,
    pub profile_scale: f64,
    pub observed: Value,
    pub aligned: bool,
}

pub struct ReplayTimeline {
    pub record: Value,
    pub source: PathBuf,
    pub rows: Vec<ReplayRow>,
    pub anchors: Vec<Anchor>,
    pub pauses: Vec<[f64; 2]>,
    pub gaps: Vec<Value>,
    pub quality: Value,
    pub telemetry_refs: Vec<Value>,
    pub configuration: Value,
    pub aligned_moves: usize,
    pub extrapolated_moves: usize,
    pub max_alignment_interval_s: f64,
    nominal: Vec<f64>,
    observed: Vec<f64>,
}

fn finite(value: &Value) -> Option<f64> {
    value.as_f64().filter(|v| v.is_finite())
}

fn merge_state(state: &mut Map<String, Value>, payload: &Value) {
    if let Some(objects) = payload.as_object() {
        for (name, fields) in objects {
            if let Some(fields) = fields.as_object() {
                let entry = state.entry(name.clone()).or_insert_with(|| json!({}));
                if let Some(current) = entry.as_object_mut() {
                    for (key, value) in fields {
                        current.insert(key.clone(), value.clone());
                    }
                }
            }
        }
    }
}

fn sensor_values(state: &Value, mapping: &Value) -> Value {
    let mut values = Map::new();
    for (object, field, key) in [
        ("extruder", "temperature", "nozzle_c"),
        ("heater_bed", "temperature", "bed_c"),
        ("heater_generic chamber", "temperature", "ambient_c"),
        ("fan", "speed", "part_fan"),
        ("gcode_move", "speed_factor", "speed_factor"),
        ("gcode_move", "extrude_factor", "extrude_factor"),
        ("extruder", "pressure_advance", "pressure_advance"),
    ] {
        if let Some(value) = state
            .get(object)
            .and_then(|v| v.get(field))
            .filter(|v| finite(v).is_some())
        {
            values.insert(key.into(), value.clone());
        }
    }
    if let Some(map) = mapping.as_object() {
        for (key, object) in map {
            if !["ambient_c", "part_fan", "aux_fan"].contains(&key.as_str()) {
                continue;
            }
            let field = if key == "ambient_c" {
                "temperature"
            } else {
                "speed"
            };
            if let Some(value) = object
                .as_str()
                .and_then(|name| state.get(name))
                .and_then(|v| v.get(field))
                .filter(|v| finite(v).is_some())
            {
                values.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(values)
}

impl ReplayTimeline {
    pub fn load(store: &Store, run: &str) -> Result<Self> {
        store.verify_run(run)?;
        let record = read(&store.run_path(run)?.join("run.json"))?;
        if record.get("state").and_then(Value::as_str) != Some("captured")
            || record
                .pointer("/quality/gcode_changed")
                .and_then(Value::as_bool)
                == Some(true)
        {
            return Err(CaptureError::new(
                "replay_identity",
                "Replay needs a finalized capture with unchanged G-code.",
                5,
            ));
        }
        let source = resolve_ref(&record["gcode"], &store.root)?;
        let source_bytes = source.metadata().map_err(super::io_error)?.len() as f64;
        let context = store.context(run)?.unwrap_or_else(|| json!({}));
        let telemetry_refs = record
            .get("telemetry")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut timeline = Self {
            record: record.clone(),
            source,
            rows: Vec::new(),
            anchors: Vec::new(),
            pauses: Vec::new(),
            gaps: Vec::new(),
            quality: record.get("quality").cloned().unwrap_or_else(|| json!({})),
            telemetry_refs,
            configuration: json!({}),
            aligned_moves: 0,
            extrapolated_moves: 0,
            max_alignment_interval_s: 0.0,
            nominal: Vec::new(),
            observed: Vec::new(),
        };
        let mut state = Map::new();
        let mut origin: Option<f64> = None;
        let mut last_clock: Option<f64> = None;
        let mut last_session: Option<Value> = None;
        let mut paused: Option<f64> = None;
        let mut last_progress = -1_i64;
        let mut disconnected: Option<f64> = None;
        for artifact in &timeline.telemetry_refs {
            let path = resolve_ref(artifact, &store.root)?;
            for line in JournalLines::open(&path)? {
                let bytes = line?;
                let row: Value = serde_json::from_slice(&bytes)
                    .map_err(|e| CaptureError::new("replay_journal_invalid", e.to_string(), 1))?;
                let kind = row.get("kind").and_then(Value::as_str).unwrap_or("");
                if kind == "disconnected" {
                    if let (Some(clock), Some(start)) = (last_clock, origin) {
                        disconnected = Some(clock - start);
                    }
                    continue;
                }
                if kind == "run_start" {
                    state = row
                        .pointer("/payload/initial_state")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    continue;
                }
                if !["status_delta", "status_snapshot", "status_query"].contains(&kind) {
                    continue;
                }
                let Some(clock) = row.pointer("/meta/printer_eventtime_s").and_then(finite) else {
                    continue;
                };
                if last_session
                    .as_ref()
                    .is_some_and(|s| Some(s) != row.get("session"))
                {
                    if let (Some(last), Some(start)) = (last_clock, origin) {
                        timeline.gaps.push(
                            json!({"reason": "recorder_session_changed", "after_s": last - start}),
                        );
                        disconnected = Some(last - start);
                    }
                    state.clear();
                }
                last_session = row.get("session").cloned();
                if last_clock.is_some_and(|x| clock < x) {
                    if kind == "status_query" {
                        continue;
                    }
                    return Err(CaptureError::new(
                        "replay_clock_reset",
                        "Printer clock reset inside this run; cannot align one timeline.",
                        1,
                    ));
                }
                merge_state(&mut state, &row["payload"]);
                let current = Value::Object(state.clone());
                let stats = &current["print_stats"];
                let start = *origin.get_or_insert(clock);
                let time_s = clock - start;
                if let Some(disconnect) = disconnected.take() {
                    timeline.gaps.push(json!({"reason": "recording_connection", "start_s": disconnect, "end_s": time_s}));
                }
                last_clock = Some(clock);
                if timeline.configuration == json!({})
                    && current
                        .pointer("/configfile/settings")
                        .is_some_and(|v| !v.is_null())
                {
                    timeline.configuration = current
                        .pointer("/configfile/settings")
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                }
                timeline.rows.push(ReplayRow {
                    time_s,
                    values: sensor_values(&current, &context["sensor_mapping"]),
                    state: stats.get("state").cloned().unwrap_or(Value::Null),
                    layer: stats
                        .pointer("/info/current_layer")
                        .cloned()
                        .unwrap_or(Value::Null),
                    session: row.get("session").cloned().unwrap_or(Value::Null),
                    seq: row.get("seq").cloned().unwrap_or(Value::Null),
                });
                let is_paused = stats.get("state").and_then(Value::as_str) == Some("paused");
                if is_paused && paused.is_none() {
                    paused = Some(time_s);
                }
                if !is_paused && let Some(at) = paused.take() {
                    timeline.pauses.push([at, time_s]);
                }
                if let Some(position) = current
                    .pointer("/virtual_sdcard/file_position")
                    .and_then(finite)
                    && position >= 0.0
                    && position <= source_bytes
                {
                    let position = position as i64;
                    let state = stats.get("state").and_then(Value::as_str).unwrap_or("");
                    if position < last_progress && ["printing", "paused"].contains(&state) {
                        return Err(CaptureError::new(
                            "replay_progress_reset",
                            "File progress moved backwards during the run.",
                            1,
                        ));
                    }
                    if position > last_progress
                        && ["printing", "paused", "complete"].contains(&state)
                    {
                        timeline.anchors.push(Anchor {
                            byte: position as usize,
                            time_s,
                        });
                        last_progress = position;
                    }
                }
            }
        }
        if let (Some(start), Some(last)) = (paused, timeline.rows.last()) {
            timeline.pauses.push([start, last.time_s]);
        }
        if timeline.anchors.len() < 2 || timeline.rows.is_empty() {
            return Err(CaptureError::new(
                "replay_progress_missing",
                "Need at least two native file-progress samples to align this run.",
                1,
            ));
        }
        Ok(timeline)
    }

    pub fn bind(&mut self, timed: &[TimedMove]) -> Result<()> {
        let source = std::fs::read(&self.source).map_err(super::io_error)?;
        let mut line_ends = vec![0_usize];
        for (index, byte) in source.iter().enumerate() {
            if *byte == b'\n' {
                line_ends.push(index + 1);
            }
        }
        if *line_ends.last().unwrap_or(&0) != source.len() {
            line_ends.push(source.len());
        }
        let wanted: Vec<_> = self
            .anchors
            .iter()
            .map(|anchor| {
                let line = line_ends
                    .partition_point(|end| *end <= anchor.byte)
                    .saturating_sub(1);
                (line, *anchor)
            })
            .collect();
        let mut at = 0;
        let mut previous_end = 0.0;
        for item in timed {
            while at < wanted.len() && wanted[at].0 < item.move_data.line {
                self.add_anchor(previous_end, wanted[at].1.time_s);
                at += 1;
            }
            previous_end = item.started_s + item.duration_s;
        }
        while at < wanted.len() {
            self.add_anchor(previous_end, wanted[at].1.time_s);
            at += 1;
        }
        if self.nominal.len() < 2 {
            return Err(CaptureError::new(
                "replay_motion_anchors_missing",
                "Progress samples do not span two distinct simulated motion times.",
                1,
            ));
        }
        Ok(())
    }

    /// Apply only recorded machine limits and declared input-shaper settings.
    /// Shaper settings are not a measurement of machine resonance.
    pub fn configure_model(&self, model: &mut Value) {
        let printer = &self.configuration["printer"];
        for (old, new) in [
            ("max_accel", "max_accel_mm_s2"),
            ("max_velocity", "max_velocity_mm_s"),
            ("minimum_cruise_ratio", "minimum_cruise_ratio"),
            ("square_corner_velocity", "square_corner_velocity_mm_s"),
        ] {
            if let Some(value) = printer.get(old).and_then(finite).filter(|v| *v >= 0.0) {
                model["machine"][new] = json!(value);
            }
        }
        let shaper = &self.configuration["input_shaper"];
        for axis in ["x", "y"] {
            let kind_key = format!("shaper_type_{axis}");
            let kind = shaper
                .get(&kind_key)
                .or_else(|| shaper.get("shaper_type"))
                .and_then(Value::as_str);
            if let Some(kind) =
                kind.filter(|k| ["zv", "mzv", "zvd", "ei", "2hump_ei", "3hump_ei"].contains(k))
            {
                model["motion"][format!("input_shaper_{axis}")] = json!(kind);
            }
            if let Some(value) = shaper
                .get(format!("shaper_freq_{axis}"))
                .and_then(finite)
                .filter(|v| *v > 0.0)
            {
                model["motion"][format!("shaper_{axis}_hz")] = json!(value);
            }
        }
    }

    fn add_anchor(&mut self, nominal: f64, observed: f64) {
        if self.nominal.last().is_some_and(|x| nominal <= *x)
            || self.observed.last().is_some_and(|x| observed <= *x)
        {
            return;
        }
        self.nominal.push(nominal);
        self.observed.push(observed);
    }

    pub fn observed_at(&self, time_s: f64) -> Value {
        if self.gaps.iter().any(|gap| {
            time_s >= gap["start_s"].as_f64().unwrap_or(f64::INFINITY)
                && time_s < gap["end_s"].as_f64().unwrap_or(f64::NEG_INFINITY)
        }) {
            return json!({});
        }
        let index = self.rows.partition_point(|row| row.time_s <= time_s);
        if index == 0 {
            json!({})
        } else {
            self.rows[index - 1].values.clone()
        }
    }

    pub fn time_at(&mut self, nominal: f64) -> (f64, bool) {
        let i = self.nominal.partition_point(|x| *x <= nominal);
        if i == 0 || i >= self.nominal.len() {
            let j = if i == 0 { 0 } else { self.nominal.len() - 1 };
            return (self.observed[j] + nominal - self.nominal[j], false);
        }
        let j = i - 1;
        let (a, b) = (self.observed[j], self.observed[i]);
        let ratio = (nominal - self.nominal[j]) / (self.nominal[i] - self.nominal[j]);
        let pauses: Vec<_> = self
            .pauses
            .iter()
            .filter(|p| p[0] < b && p[1] > a)
            .map(|p| [p[0].max(a), p[1].min(b)])
            .collect();
        let active = (b - a - pauses.iter().map(|p| p[1] - p[0]).sum::<f64>()).max(0.0);
        let mut t = a + ratio * active;
        for pause in pauses {
            if t >= pause[0] {
                t += pause[1] - pause[0];
            }
        }
        self.max_alignment_interval_s = self.max_alignment_interval_s.max(b - a);
        (t.min(b), true)
    }

    pub fn align(&mut self, timed: &[TimedMove]) -> Result<Vec<ReplayAlignedMove>> {
        if self.nominal.len() < 2 {
            self.bind(timed)?;
        }
        let mut result = Vec::with_capacity(timed.len());
        let mut last_end = 0.0;
        for item in timed {
            let (start, ok_start) = self.time_at(item.started_s);
            let (end, ok_end) = self.time_at(item.started_s + item.duration_s);
            let start = start.max(last_end);
            let end = end.max(start);
            let paused = self
                .pauses
                .iter()
                .map(|p| (end.min(p[1]) - start.max(p[0])).max(0.0))
                .sum::<f64>();
            let actual = if item.move_data.kind == crate::sim_engine::process::Kind::Barrier {
                0.0 // The preceding aligned motion already includes its queue drain.
            } else {
                (end - start - paused).max(1e-9)
            };
            let mut move_data = item.move_data.clone();
            if actual > 0.0 {
                if let Some(feed) = move_data.feed_mm_s.as_mut() {
                    *feed *= item.duration_s / actual;
                }
            }
            if move_data.kind == crate::sim_engine::process::Kind::Dwell {
                move_data.seconds = actual;
            }
            let aligned = ok_start && ok_end;
            self.aligned_moves += usize::from(aligned);
            self.extrapolated_moves += usize::from(!aligned);
            result.push(ReplayAlignedMove {
                move_data,
                started_s: start,
                duration_s: actual,
                profile_scale: actual / item.duration_s.max(1e-9),
                observed: self.observed_at(start),
                aligned,
            });
            last_end = end;
        }
        Ok(result)
    }

    pub fn report(&self) -> Value {
        json!({"schema": "3dp/replay/1", "run": self.record["id"], "gcode": self.record["gcode"],
            "telemetry": self.telemetry_refs, "capture_quality": self.quality, "samples": self.rows.len(),
            "progress_anchors": self.anchors.len(), "aligned_moves": self.aligned_moves,
            "extrapolated_moves": self.extrapolated_moves, "pauses_s": self.pauses,
            "max_alignment_interval_s": self.max_alignment_interval_s, "gaps": self.gaps,
            "recorded_configuration": self.configuration,
            "basis": "Native eventtime, sampled file bytes and nominal kinematics between anchors; sample-held sensors.",
            "limitations": ["File position is queued/read progress, not executed or measured position.",
                "Pause transitions are sample bounded; a pause inside one move is placed at its end.",
                "Heater temperature is not bead temperature; fan PWM is not measured air speed.",
                "Replay is retrospective diagnosis, never a before-print validation prediction."]})
    }
}

fn simulation_error(error: SimFailure) -> CaptureError {
    CaptureError::new(error.code, error.message, error.exit_code)
}

pub fn replay(
    store: &Store,
    run_id: &str,
    output: &Path,
    model: Option<&str>,
    region: Option<&str>,
    thermal: &str,
) -> Result<Value> {
    if output.is_file()
        || output.is_dir()
            && fs::read_dir(output)
                .map_err(super::io_error)?
                .next()
                .is_some()
    {
        return Err(CaptureError::new(
            "output_exists",
            "Choose a fresh replay output directory.",
            5,
        ));
    }
    let mut timeline = ReplayTimeline::load(store, run_id)?;
    let context = store.local_context(run_id)?;
    let options = SimOptions {
        model: model.map(str::to_owned),
        region: input::parse_region(region).map_err(simulation_error)?,
        thermal: thermal.to_owned(),
        features: context.get("features").cloned(),
        context,
        ..SimOptions::default()
    };
    let source = timeline.source.clone();
    let mut result = run::run_replay(&source, &options, &mut timeline).map_err(simulation_error)?;
    result
        .write_output(&OutputOptions {
            directory: output.to_path_buf(),
            force: false,
            no_mesh: true,
            ply: false,
            colour: None,
            mesh_max_elements: 1_000_000,
        })
        .map_err(simulation_error)?;
    let replay_path = output.join("replay.json");
    let mut replay_record = timeline.report();
    replay_record["meta"] = stamp();
    write(&replay_path, &replay_record)?;
    let report = artifact(&output.join("simulation.json")).map_err(super::io_error)?;
    let replay = artifact(&replay_path).map_err(super::io_error)?;
    Ok(json!({"report": report, "replay": replay,
        "summary": result.report["summary"], "purpose": "retrospective_diagnosis"}))
}
