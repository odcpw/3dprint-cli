//! One bounded, read-only view of the manufacturing choices in an actual slice.

use crate::cost;
use crate::evidence::{Artifact, artifact, verify};
use crate::toolpaths::{Parser, Segment, is_model_role};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

const MAX_GCODE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_LINES: usize = 5_000_000;

#[derive(Debug)]
pub struct IntelFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl IntelFailure {
    fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}

fn input_error(path: &Path, error: impl std::fmt::Display) -> IntelFailure {
    IntelFailure::new("invalid_input", format!("{}: {error}", path.display()), 2)
}

fn read_json(path: &Path) -> Result<Value, IntelFailure> {
    if fs::metadata(path)
        .map_err(|error| input_error(path, error))?
        .len()
        > 8 * 1024 * 1024
    {
        return Err(input_error(path, "JSON report exceeds 8 MiB"));
    }
    serde_json::from_slice(&fs::read(path).map_err(|error| input_error(path, error))?)
        .map_err(|error| input_error(path, error))
}

fn optional_report(
    directory: &Path,
    name: &str,
) -> Result<Option<(Artifact, Value)>, IntelFailure> {
    let path = directory.join(name);
    if !path.exists() {
        return Ok(None);
    }
    let source = artifact(&path).map_err(|error| input_error(&path, error))?;
    let report = read_json(&path)?;
    verify(&source).map_err(|error| IntelFailure::new("artifact_changed", error.to_string(), 5))?;
    Ok(Some((source, report)))
}

#[derive(Default)]
struct Deposition {
    paths: usize,
    length_mm: f64,
    extrusion_mm: f64,
    speed_length: BTreeMap<u64, f64>,
    speed_unknown_length_mm: f64,
}

impl Deposition {
    fn add(&mut self, segment: &Segment) {
        let length = segment
            .start
            .iter()
            .zip(segment.end)
            .map(|(a, b)| (a - b).powi(2))
            .sum::<f64>()
            .sqrt();
        self.paths += 1;
        self.length_mm += length;
        self.extrusion_mm += segment.extrusion_mm;
        if let Some(speed) = segment.feed_mm_min.filter(|speed| *speed > 0.0) {
            *self
                .speed_length
                .entry((speed / 60.0).to_bits())
                .or_default() += length;
        } else {
            self.speed_unknown_length_mm += length;
        }
    }

    fn percentile(&self, fraction: f64) -> Option<f64> {
        let total = self.speed_length.values().sum::<f64>();
        if total == 0.0 {
            return None;
        }
        let target = total * fraction;
        let mut distance = 0.0;
        for (bits, length) in &self.speed_length {
            distance += length;
            if distance >= target {
                return Some(f64::from_bits(*bits));
            }
        }
        self.speed_length
            .keys()
            .next_back()
            .map(|bits| f64::from_bits(*bits))
    }

    fn value(&self) -> Value {
        json!({
            "paths":self.paths,
            "length_mm":self.length_mm,
            "extrusion_mm":self.extrusion_mm,
            "gcode_feed_mm_s":{
                "p10":self.percentile(0.10),
                "median":self.percentile(0.50),
                "p90":self.percentile(0.90),
                "unknown_length_mm":self.speed_unknown_length_mm,
                "weight":"deposited path length"
            }
        })
    }
}

#[derive(Default)]
struct Layer {
    z_mm: Option<f64>,
    model_tools: BTreeSet<u32>,
    all_tools: BTreeSet<u32>,
    tool_changes: usize,
    model_length_mm: f64,
}

fn resolved_source(source: &Path) -> (PathBuf, PathBuf) {
    if source.is_dir() {
        (source.join("plate_1.gcode"), source.to_path_buf())
    } else {
        (
            source.to_path_buf(),
            source.parent().unwrap_or(Path::new(".")).to_path_buf(),
        )
    }
}

pub fn analyse(source: &Path) -> Result<Value, IntelFailure> {
    analyse_with_context(source, None)
}

fn object_name(line: &str, prefix: &str) -> Option<String> {
    let value = line.trim().strip_prefix(prefix)?;
    if let Some(quoted) = value.strip_prefix('"') {
        quoted.split('"').next().map(str::to_owned)
    } else {
        value.split_whitespace().next().map(str::to_owned)
    }
}

pub fn analyse_with_context(source: &Path, context: Option<&Path>) -> Result<Value, IntelFailure> {
    let (gcode, directory) = resolved_source(source);
    let context_artifact = context
        .map(artifact)
        .transpose()
        .map_err(|error| IntelFailure::new("invalid_context", error.to_string(), 2))?;
    let context_value = context.map(read_json).transpose()?.unwrap_or(Value::Null);
    let support_objects = match context_value.get("sacrificial_support_objects") {
        None => BTreeSet::new(),
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| {
                name.as_str()
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        IntelFailure::new(
                            "invalid_context",
                            "sacrificial_support_objects must contain exact nonempty names",
                            2,
                        )
                    })
            })
            .collect::<Result<BTreeSet<_>, _>>()?,
        Some(_) => {
            return Err(IntelFailure::new(
                "invalid_context",
                "sacrificial_support_objects must be an array",
                2,
            ));
        }
    };
    let mut seen_support_objects = BTreeSet::new();
    let mut current_object = String::new();
    let mut sacrificial_length_mm = 0.0;
    let mut object_model_length_mm = BTreeMap::<String, f64>::new();
    let metadata = fs::metadata(&gcode).map_err(|error| input_error(&gcode, error))?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_GCODE_BYTES {
        return Err(input_error(
            &gcode,
            "G-code must be a nonempty file of at most 256 MiB",
        ));
    }
    let gcode_artifact = artifact(&gcode).map_err(|error| input_error(&gcode, error))?;
    let summary = optional_report(&directory, "summary.json")?;
    if let Some((_, report)) = &summary
        && report["gcode"]["sha256"].as_str() != Some(&gcode_artifact.sha256)
    {
        return Err(IntelFailure::new(
            "artifact_changed",
            "The slice summary names different G-code. Re-slice or inspect the saved attempt.",
            5,
        ));
    }
    let result = optional_report(&directory, "result.json")?;
    let slicer = result
        .as_ref()
        .map(|(_, raw)| {
            cost::analyse_qidi(raw)
                .map_err(|error| input_error(&directory.join("result.json"), error))
        })
        .transpose()?;
    let support_coverage_path = directory.join("support-coverage.json");
    let support_coverage = support_coverage_path
        .is_file()
        .then(|| {
            artifact(&support_coverage_path)
                .map_err(|error| input_error(&support_coverage_path, error))
        })
        .transpose()?;

    let mut parser =
        Parser::new(1.0, 0.01, MAX_LINES).map_err(|error| input_error(&gcode, error))?;
    let mut roles: BTreeMap<String, Deposition> = BTreeMap::new();
    let mut tools: BTreeMap<u32, Deposition> = BTreeMap::new();
    let mut layers: BTreeMap<usize, Layer> = BTreeMap::new();
    let mut model_ranges: BTreeMap<u32, [f64; 2]> = BTreeMap::new();
    let mut prior_model_tool = None;
    let mut model_tool_transitions = 0_usize;
    let input = BufReader::new(File::open(&gcode).map_err(|error| input_error(&gcode, error))?);
    for (index, line) in input.lines().enumerate() {
        let line = line.map_err(|error| input_error(&gcode, error))?;
        if let Some(name) = object_name(&line, "EXCLUDE_OBJECT_START NAME=") {
            current_object = name;
        }
        let before_tool = parser.current_tool();
        let segments = parser
            .consume(index + 1, &line)
            .map_err(|error| input_error(&gcode, error))?;
        let after_tool = parser.current_tool();
        if before_tool.is_some() && after_tool.is_some() && before_tool != after_tool {
            layers.entry(parser.layer).or_default().tool_changes += 1;
        }
        for segment in segments {
            let sacrificial =
                support_objects.contains(&current_object) && is_model_role(&segment.role);
            let role = if sacrificial {
                "Support"
            } else {
                &segment.role
            };
            let length_mm = segment
                .start
                .iter()
                .zip(segment.end)
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f64>()
                .sqrt();
            if is_model_role(&segment.role) && !current_object.is_empty() {
                *object_model_length_mm
                    .entry(current_object.clone())
                    .or_default() += length_mm;
            }
            if sacrificial {
                seen_support_objects.insert(current_object.clone());
                sacrificial_length_mm += length_mm;
            }
            roles.entry(role.to_owned()).or_default().add(&segment);
            tools.entry(segment.tool).or_default().add(&segment);
            let layer = layers.entry(segment.layer).or_default();
            layer.z_mm = Some(
                layer
                    .z_mm
                    .map_or(segment.end_z, |old| old.max(segment.end_z)),
            );
            layer.all_tools.insert(segment.tool);
            if is_model_role(role) {
                layer.model_tools.insert(segment.tool);
                layer.model_length_mm += segment
                    .start
                    .iter()
                    .zip(segment.end)
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f64>()
                    .sqrt();
                let range = model_ranges
                    .entry(segment.tool)
                    .or_insert([f64::INFINITY, f64::NEG_INFINITY]);
                range[0] = range[0].min(segment.start[2]).min(segment.end[2]);
                range[1] = range[1].max(segment.start[2]).max(segment.end[2]);
                if prior_model_tool.is_some_and(|tool| tool != segment.tool) {
                    model_tool_transitions += 1;
                }
                prior_model_tool = Some(segment.tool);
            }
        }
        if object_name(&line, "EXCLUDE_OBJECT_END NAME=").is_some() {
            current_object.clear();
        }
    }
    if let Some(missing) = support_objects.difference(&seen_support_objects).next() {
        return Err(IntelFailure::new(
            "support_object_missing",
            format!(
                "Declared sacrificial support object {missing:?} has no deposited paths in the G-code."
            ),
            2,
        ));
    }
    verify(&gcode_artifact)
        .map_err(|error| IntelFailure::new("artifact_changed", error.to_string(), 5))?;
    if let Some(reference) = &context_artifact {
        verify(reference)
            .map_err(|error| IntelFailure::new("artifact_changed", error.to_string(), 5))?;
    }
    let model_tools = model_ranges.keys().copied().collect::<Vec<_>>();
    let overlapping_layers = layers
        .values()
        .filter(|layer| layer.model_tools.len() > 1)
        .count();
    let mut busiest = layers
        .iter()
        .filter(|(_, layer)| layer.tool_changes > 0)
        .map(|(number, layer)| {
            json!({"layer":number,"z_mm":layer.z_mm,"tool_changes":layer.tool_changes,
            "model_tools":layer.model_tools,"model_length_mm":layer.model_length_mm})
        })
        .collect::<Vec<_>>();
    busiest.sort_by(|a, b| {
        b["tool_changes"]
            .as_u64()
            .cmp(&a["tool_changes"].as_u64())
            .then_with(|| a["layer"].as_u64().cmp(&b["layer"].as_u64()))
    });
    busiest.truncate(10);
    let gcode_changes = layers
        .values()
        .map(|layer| layer.tool_changes)
        .sum::<usize>();
    let by_role = roles
        .into_iter()
        .map(|(name, stats)| (name, stats.value()))
        .collect::<BTreeMap<_, _>>();
    let by_tool = tools
        .into_iter()
        .map(|(name, stats)| (name.to_string(), stats.value()))
        .collect::<BTreeMap<_, _>>();
    let support_length = ["Support", "Support interface", "Support transition"]
        .iter()
        .filter_map(|role| {
            by_role
                .get(*role)
                .and_then(|stats| stats["length_mm"].as_f64())
        })
        .sum::<f64>();
    let estimated_changes = slicer
        .as_ref()
        .and_then(|report| report["filament_changes"].as_u64());
    let possible_sacrificial_objects = object_model_length_mm
        .iter()
        .filter(|(name, _)| {
            name.to_ascii_lowercase().contains("support") && !support_objects.contains(*name)
        })
        .map(|(name, length)| json!({"name":name,"model_labelled_path_mm":length}))
        .collect::<Vec<_>>();
    let focus = [
        (!possible_sacrificial_objects.is_empty()).then(|| json!({"kind":"support_identity",
            "observation":format!("{} G-code object(s) have support in their name but model-labelled extrusion",possible_sacrificial_objects.len()),
            "choice":"Check the source 3MF. If these are sacrificial, name them exactly in a --context JSON and rerun print-intel and simulate preview; object names alone do not change classification."})),
        (model_tools.len() > 1).then(|| json!({"kind":"colour",
            "observation":format!("{} model tools, {} layers with overlapping model colours, {} slicer-reported changes",model_tools.len(),overlapping_layers,
                estimated_changes.map_or("unknown".to_owned(),|value|value.to_string())),
            "choice":"Compare height bands, larger printable colour regions, separate parts and an actual alternative slice. Keep detail at the visible boundaries; cost and clearance decide the route."})),
        (support_length > 0.0).then(|| json!({"kind":"support",
            "observation":format!("{support_length:.1} mm of support and interface paths"),
            "choice":"Inspect actual contacts, access for clipping and the surface left after removal. Test a local support placement or orientation change before changing the whole sculpture."})),
        by_role.get("Outer wall").and_then(|stats| stats["gcode_feed_mm_s"]["median"].as_f64())
            .map(|speed| json!({"kind":"surface_speed","observation":format!("Outer walls carry a length-weighted median F feed of {speed:.1} mm/s"),
                "choice":"Compare the visible feature's wall, overhang and top-surface paths before choosing local speed or layer-height changes."})),
    ].into_iter().flatten().collect::<Vec<_>>();
    Ok(json!({
        "gcode":gcode_artifact,
        "context":context_artifact,
        "slice_summary":summary.as_ref().map(|(source, _)| source),
        "slicer_result":result.as_ref().map(|(source, _)| source),
        "slicer_estimates":slicer.as_ref().map(|report| json!({
            "filament_changes":report["filament_changes"],"total_g":report["total_g"],
            "model_and_support_g":report["model_and_support_g"],"overhead_g":report["overhead_g"],
            "overhead_percent_of_total":report["overhead_percent_of_total"],
            "time_s":report["time_s"],"flush_s":report["flush_s"],"prime_tower_s":report["prime_tower_s"]
        })),
        "support_coverage":support_coverage,
        "deposition":{"by_role":by_role,"by_tool":by_tool,"layers_with_deposition":layers.len(),
            "complete_explicit_paths":parser.issue_count==0,"issue_count":parser.issue_count,"issues":parser.issues},
        "colour":{"model_tools":model_tools,"model_tool_z_ranges_mm":model_ranges,"layers_with_multiple_model_tools":overlapping_layers,
            "gcode_tool_changes":gcode_changes,"model_tool_transitions":model_tool_transitions,
            "slicer_estimated_changes":estimated_changes,"busiest_change_layers":busiest},
        "support":{"path_length_mm":support_length,"interface":by_role.get("Support interface"),
            "sacrificial_objects":support_objects,"sacrificial_path_length_mm":sacrificial_length_mm,
            "possible_sacrificial_objects":possible_sacrificial_objects},
        "focus":focus,
        "scope":"Read-only evidence from explicit G-code and available slicer reports. F feed rates exclude firmware acceleration, M220 and flow limits. Slicer overhead is total minus model/support mass, not a pure purge measurement. Colour alternatives, support release, appearance and physical success require a new slice or a print; no printer is contacted."
    }))
}
