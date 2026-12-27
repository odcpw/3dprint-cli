//! Exact, bounded checks of slicer-commanded paths and embedded QIDI projects.

use crate::evidence::{artifact, verify};
use crate::toolpaths::{Parser, is_model_role};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use zip::ZipArchive;

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const STEP: f64 = 0.25;
const CHORD_ERROR: f64 = 0.01;

#[derive(Clone)]
struct Zone {
    name: String,
    bounds: [[f64; 3]; 2],
    tool: u32,
    min_samples: usize,
    roles: Option<Vec<String>>,
    halfspace: Option<[f64; 4]>,
}

fn numeric(value: &Value) -> Option<f64> {
    value.as_f64().filter(|value| value.is_finite())
}

fn coordinates(value: &Value) -> Option<[f64; 3]> {
    let array = value.as_array()?;
    if array.len() != 3 {
        return None;
    }
    Some([
        numeric(&array[0])?,
        numeric(&array[1])?,
        numeric(&array[2])?,
    ])
}

fn zones(spec: Option<&Value>) -> Result<Vec<Zone>, String> {
    let Some(spec) = spec else {
        return Ok(Vec::new());
    };
    if spec["schema"] != "3dp/toolpath-expectations/1"
        || spec
            .as_object()
            .is_none_or(|map| map.len() != 2 || !map.contains_key("zones"))
    {
        return Err("Expected 3dp/toolpath-expectations/1 and zones".to_owned());
    }
    let array = spec["zones"]
        .as_array()
        .filter(|array| (1..=32).contains(&array.len()))
        .ok_or("Use 1–32 spatial zones")?;
    let mut seen = std::collections::HashSet::new();
    let mut result = Vec::with_capacity(array.len());
    for zone in array {
        let object = zone
            .as_object()
            .ok_or("Zone needs name, box_mm, zero-based tool and min_samples")?;
        if object.keys().any(|key| {
            ![
                "name",
                "box_mm",
                "tool",
                "min_samples",
                "roles",
                "halfspace",
            ]
            .contains(&key.as_str())
        }) || ["name", "box_mm", "tool", "min_samples"]
            .iter()
            .any(|key| !object.contains_key(*key))
        {
            return Err("Zone needs name, box_mm, zero-based tool and min_samples".to_owned());
        }
        let name = zone["name"]
            .as_str()
            .filter(|name| !name.is_empty())
            .ok_or("Zone names must be unique")?;
        if !seen.insert(name.to_owned()) {
            return Err("Zone names must be unique".to_owned());
        }
        let pair = zone["box_mm"]
            .as_array()
            .filter(|pair| pair.len() == 2)
            .ok_or("Zone box requires finite XYZ bounds")?;
        let lower = coordinates(&pair[0]).ok_or("Zone box requires finite XYZ bounds")?;
        let upper = coordinates(&pair[1]).ok_or("Zone box requires finite XYZ bounds")?;
        if (0..3).any(|axis| lower[axis] >= upper[axis]) {
            return Err("Zone bounds must increase".to_owned());
        }
        let tool = zone["tool"]
            .as_u64()
            .filter(|tool| *tool <= 3)
            .ok_or("Zone tool must be 0–3 and sample minimum positive")?;
        let min_samples = zone["min_samples"]
            .as_u64()
            .filter(|count| *count >= 1)
            .ok_or("Zone tool must be 0–3 and sample minimum positive")?;
        let roles = if let Some(value) = zone.get("roles") {
            let list = value
                .as_array()
                .filter(|list| {
                    !list.is_empty()
                        && list
                            .iter()
                            .all(|role| role.as_str().is_some_and(is_model_role))
                })
                .ok_or("Unknown model roles")?;
            Some(
                list.iter()
                    .map(|role| role.as_str().unwrap().to_owned())
                    .collect(),
            )
        } else {
            None
        };
        let halfspace = if let Some(value) = zone.get("halfspace") {
            let list = value
                .as_array()
                .filter(|list| list.len() == 4)
                .ok_or("Halfspace is [nx,ny,nz,d], with n dot position >= d")?;
            let values = [
                numeric(&list[0]),
                numeric(&list[1]),
                numeric(&list[2]),
                numeric(&list[3]),
            ];
            if values.iter().any(Option::is_none)
                || values[..3].iter().all(|value| value == &Some(0.0))
            {
                return Err("Halfspace is [nx,ny,nz,d], with n dot position >= d".to_owned());
            }
            Some(values.map(Option::unwrap))
        } else {
            None
        };
        result.push(Zone {
            name: name.to_owned(),
            bounds: [lower, upper],
            tool: tool as u32,
            min_samples: min_samples as usize,
            roles,
            halfspace,
        });
    }
    Ok(result)
}

pub fn validate_expectations(spec: &Value) -> Result<(), String> {
    zones(Some(spec)).map(|_| ())
}

fn inside(point: [f64; 3], zone: &Zone) -> bool {
    (0..3).all(|axis| zone.bounds[0][axis] <= point[axis] && point[axis] <= zone.bounds[1][axis])
        && zone.halfspace.is_none_or(|plane| {
            (0..3).map(|axis| plane[axis] * point[axis]).sum::<f64>() >= plane[3]
        })
}

fn reopen_project(path: &Path, gcode: &Value) -> Result<Value, String> {
    let project = artifact(path).map_err(|error| error.to_string())?;
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|error| error.to_string())?;
    for name in ["Metadata/plate_1.gcode", "Metadata/project_settings.config"] {
        if archive.file_names().filter(|item| *item == name).count() != 1 {
            return Err("Project must contain one plate G-code and settings file".to_owned());
        }
    }
    let mut embedded = archive
        .by_name("Metadata/plate_1.gcode")
        .map_err(|error| error.to_string())?;
    let size = fs::metadata(
        gcode["path"]
            .as_str()
            .ok_or("Invalid G-code artifact path")?,
    )
    .map_err(|error| error.to_string())?
    .len();
    if embedded.size() != size {
        return Err("Embedded G-code size differs".to_owned());
    }
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0_u8; 1024 * 1024];
    loop {
        let count = embedded
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        use sha2::Digest;
        hasher.update(&buffer[..count]);
    }
    use sha2::Digest;
    let hash = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if hash != gcode["sha256"] {
        return Err("Embedded project G-code differs from analyzed file".to_owned());
    }
    drop(embedded);
    let mut settings = archive
        .by_name("Metadata/project_settings.config")
        .map_err(|error| error.to_string())?;
    if settings.size() > 8 * 1024 * 1024 {
        return Err("Project settings exceed 8 MiB".to_owned());
    }
    let mut content = Vec::new();
    settings
        .read_to_end(&mut content)
        .map_err(|error| error.to_string())?;
    let decoded: Value = serde_json::from_slice(&content).map_err(|error| error.to_string())?;
    if !decoded.is_object() {
        return Err("Malformed project settings".to_owned());
    }
    verify(&project).map_err(|error| error.to_string())?;
    let mut selected = Map::new();
    for key in [
        "nozzle_diameter",
        "filament_colour",
        "layer_height",
        "printable_area",
    ] {
        selected.insert(
            key.to_owned(),
            decoded.get(key).cloned().unwrap_or(Value::Null),
        );
    }
    Ok(
        json!({"artifact":project,"embedded_gcode_sha256":hash,"matches_analyzed_gcode":true,"settings":selected}),
    )
}

fn reopen_project_bounded(path: &Path, gcode: &Value) -> Result<Value, String> {
    let path = path.to_path_buf();
    let gcode = gcode.clone();
    std::thread::Builder::new()
        .name("3dp-project-zip".to_owned())
        .stack_size(4 * 1024 * 1024)
        .spawn(move || reopen_project(&path, &gcode))
        .map_err(|error| error.to_string())?
        .join()
        .map_err(|_| "Project ZIP reader failed".to_owned())?
}

struct Model {
    segments: usize,
    extrusion_mm: f64,
    lower: [f64; 3],
    upper: [f64; 3],
}

impl Model {
    fn new() -> Self {
        Self {
            segments: 0,
            extrusion_mm: 0.0,
            lower: [f64::INFINITY; 3],
            upper: [f64::NEG_INFINITY; 3],
        }
    }
    fn add(&mut self, start: [f64; 3], end: [f64; 3], extrusion: f64) {
        self.segments += 1;
        self.extrusion_mm += extrusion;
        for point in [start, end] {
            for ((lower, upper), coordinate) in
                self.lower.iter_mut().zip(self.upper.iter_mut()).zip(point)
            {
                *lower = lower.min(coordinate);
                *upper = upper.max(coordinate);
            }
        }
    }
    fn value(&self) -> Value {
        json!({"segments":self.segments,"extrusion_mm":self.extrusion_mm,"bounds_mm":[self.lower,self.upper]})
    }
}

pub fn analyze(
    gcode: &Path,
    expectations: Option<&Value>,
    project: Option<&Path>,
    max_lines: usize,
    max_samples: usize,
    implementation: &Path,
) -> Result<Value, String> {
    let source = artifact(gcode).map_err(|error| error.to_string())?;
    if fs::metadata(gcode)
        .map_err(|error| error.to_string())?
        .len()
        > MAX_BYTES
    {
        return Err("G-code exceeds 256 MiB analysis budget".to_owned());
    }
    let zones = zones(expectations)?;
    if !(1..=15_000_000).contains(&max_samples) {
        return Err("Sample budget must be an integer in [1,15000000]".to_owned());
    }
    let mut parser = Parser::new(STEP, CHORD_ERROR, max_lines)?;
    let mut model: BTreeMap<String, Model> = BTreeMap::new();
    let mut roles: HashMap<String, f64> = HashMap::new();
    let mut counts: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut wrong: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for zone in &zones {
        counts.insert(zone.name.clone(), BTreeMap::new());
        wrong.insert(zone.name.clone(), Vec::new());
    }
    let mut samples = 0_usize;
    let input = File::open(gcode).map_err(|error| error.to_string())?;
    for (index, line) in BufReader::new(input).lines().enumerate() {
        let line = line.map_err(|error| error.to_string())?;
        for segment in parser.consume(index + 1, &line)? {
            let key = format!("{}:{}", segment.role, segment.tool);
            *roles.entry(key).or_default() += segment.extrusion_mm;
            if !is_model_role(&segment.role) {
                continue;
            }
            model
                .entry(segment.tool.to_string())
                .or_insert_with(Model::new)
                .add(segment.start, segment.end, segment.extrusion_mm);
            let length = (0..3)
                .map(|axis| (segment.start[axis] - segment.end[axis]).powi(2))
                .sum::<f64>()
                .sqrt();
            let count = ((length / STEP).ceil() as usize).max(1);
            samples = samples
                .checked_add(count)
                .ok_or("Spatial sample budget exceeded")?;
            if samples > max_samples {
                return Err("Spatial sample budget exceeded".to_owned());
            }
            for position in 0..count {
                let t = (position as f64 + 0.5) / count as f64;
                let point = std::array::from_fn(|axis| {
                    segment.start[axis] + (segment.end[axis] - segment.start[axis]) * t
                });
                for zone in &zones {
                    if zone
                        .roles
                        .as_ref()
                        .is_some_and(|roles| !roles.contains(&segment.role))
                        || !inside(point, zone)
                    {
                        continue;
                    }
                    *counts
                        .get_mut(&zone.name)
                        .unwrap()
                        .entry(segment.tool.to_string())
                        .or_default() += 1;
                    if segment.tool != zone.tool && wrong[&zone.name].len() < 12 {
                        wrong.get_mut(&zone.name).unwrap().push(json!({"line":segment.line,"position_mm":point,"tool":segment.tool,"role":segment.role}));
                    }
                }
            }
        }
    }
    verify(&source).map_err(|error| error.to_string())?;
    let mut results = Vec::new();
    for zone in &zones {
        let by_tool = &counts[&zone.name];
        let total: usize = by_tool.values().sum();
        let mismatches = total - by_tool.get(&zone.tool.to_string()).copied().unwrap_or(0);
        results.push(
            json!({"name":zone.name,"expected_tool":zone.tool,"samples_by_tool":by_tool,
            "wrong_samples":mismatches,"passed":total>=zone.min_samples && mismatches==0,
            "missing_feature":total<zone.min_samples,"examples":wrong[&zone.name]}),
        );
    }
    let spatially_verified = !zones.is_empty()
        && !model.is_empty()
        && parser.issue_count == 0
        && results.iter().all(|result| result["passed"] == true);
    let model = Value::Object(
        model
            .into_iter()
            .map(|(key, value)| (key, value.value()))
            .collect(),
    );
    Ok(json!({
        "schema":"3dp/toolpaths/1","gcode":source,
        "implementation":artifact(implementation).map_err(|error|error.to_string())?,
        "project":project.map(|path|reopen_project_bounded(path,&json!(source))).transpose()?,
        "complete_explicit_paths":parser.issue_count==0,"issues":parser.issues,"issue_count":parser.issue_count,
        "opaque_firmware_macros":parser.opaque,
        "dialect":"QIDI explicit paths with Klipper G90/G91 + M82/M83 semantics",
        "model_by_tool":model,"extrusion_mm_by_role_tool":roles,
        "sample_step_mm":STEP,"arc_chord_error_mm":CHORD_ERROR,"spatial_samples":samples,"zones":results,
        "lines_analyzed":parser.lines,"analysis_budget":{"max_lines":max_lines,"max_samples":max_samples,"max_bytes":MAX_BYTES},
        "spatially_verified":spatially_verified,
        "scope":"Explicit slicer-commanded model extrusion only, sampled between endpoints; opaque firmware macro internals and physical print behaviour unverified. Unknown XYZ after macros must be reestablished before model extrusion. Surface zones do not establish all internal material volumes."
    }))
}
