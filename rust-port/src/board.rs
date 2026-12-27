//! Native KiCad export parsing and enclosure handoff. pcbnew remains an external engine.

use crate::evidence::{digest, digest_bytes, write_json};
use crate::repository;
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const CANONICAL_EXCLUDES: &str = "HEADER FILE_NAME(...); — the export wall-clock time and the -o filename; every DATA-section line is kept";

#[derive(Debug)]
pub struct BoardFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
    pub field: Option<&'static str>,
    pub payload: Box<Value>,
}

fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> BoardFailure {
    BoardFailure {
        code,
        message: message.into(),
        exit_code,
        field: None,
        payload: Box::new(json!({})),
    }
}
fn input(error: impl std::fmt::Display) -> BoardFailure {
    fail("invalid_input", error.to_string(), 2)
}
fn number(value: f64, places: i32) -> f64 {
    let multiplier = 10_f64.powi(places);
    ((value * multiplier).round() / multiplier) + 0.0
}
fn path_text(path: &Path) -> String {
    path.display().to_string()
}
fn vec2(value: &Value) -> Option<[f64; 2]> {
    let items = value.as_array()?;
    Some([items.first()?.as_f64()?, items.get(1)?.as_f64()?])
}

pub fn canonical_step(path: &Path) -> Result<(String, usize), BoardFailure> {
    let text = fs::read_to_string(path).map_err(input)?;
    let Some((head, rest)) = text.split_once("ENDSEC;") else {
        return Ok((digest_bytes(text.as_bytes()), 0));
    };
    let expression = Regex::new(r"(?ms)^FILE_NAME\(.*?\);[ \t]*\r?\n?").expect("static regex");
    let removed = expression.find_iter(head).count();
    let canonical = format!("{}ENDSEC;{rest}", expression.replace_all(head, ""));
    Ok((digest_bytes(canonical.as_bytes()), removed))
}

pub fn parse_dxf(path: &Path) -> Result<Value, BoardFailure> {
    let text = fs::read_to_string(path).map_err(input)?;
    let tokens: Vec<&str> = text.lines().collect();
    let mut section = String::new();
    let mut key = String::new();
    let mut kind = String::new();
    let mut values = HashMap::<i32, f64>::new();
    let mut units: Option<i64> = None;
    let mut counts = BTreeMap::<String, usize>::new();
    let mut points = Vec::<[f64; 2]>::new();
    let mut circles = Vec::<Value>::new();
    let flush = |kind: &str,
                 values: &HashMap<i32, f64>,
                 counts: &mut BTreeMap<String, usize>,
                 points: &mut Vec<[f64; 2]>,
                 circles: &mut Vec<Value>| {
        let x = values.get(&10).copied();
        let y = values.get(&20).copied();
        let radius = values.get(&40).copied();
        match kind {
            "LINE"
                if x.is_some()
                    && y.is_some()
                    && values.contains_key(&11)
                    && values.contains_key(&21) =>
            {
                points.push([x.unwrap(), y.unwrap()]);
                points.push([values[&11], values[&21]]);
            }
            "CIRCLE" if x.is_some() && y.is_some() && radius.is_some() => {
                let (x, y, r) = (x.unwrap(), y.unwrap(), radius.unwrap());
                points.push([x - r, y - r]);
                points.push([x + r, y + r]);
                circles.push(
                    json!({"center_mm":[number(x,6),number(y,6)],"diameter_mm":number(2.0*r,6)}),
                );
            }
            "ARC" if x.is_some() && y.is_some() && radius.is_some() => {
                let (x, y, r) = (x.unwrap(), y.unwrap(), radius.unwrap());
                let start = values
                    .get(&50)
                    .copied()
                    .unwrap_or(0.0)
                    .rem_euclid(360.0)
                    .to_radians();
                let sweep = (values.get(&51).copied().unwrap_or(0.0)
                    - values.get(&50).copied().unwrap_or(0.0))
                .rem_euclid(360.0)
                .to_radians();
                for angle in [start, start + sweep] {
                    points.push([x + r * angle.cos(), y + r * angle.sin()]);
                }
                for quarter in 0..4 {
                    let angle = (quarter as f64) * std::f64::consts::FRAC_PI_2;
                    if (angle - start).rem_euclid(2.0 * std::f64::consts::PI) <= sweep {
                        points.push([x + r * angle.cos(), y + r * angle.sin()]);
                    }
                }
            }
            _ => return,
        }
        *counts.entry(kind.to_owned()).or_default() += 1;
    };
    for pair in tokens.as_chunks::<2>().0 {
        let Ok(code) = pair[0].trim().parse::<i32>() else {
            break;
        };
        let value = pair[1].trim();
        if code == 0 {
            flush(&kind, &values, &mut counts, &mut points, &mut circles);
            kind.clear();
            values.clear();
            if value == "SECTION" {
                section = "PENDING".to_owned();
            } else if value == "ENDSEC" {
                section.clear();
            } else if section == "ENTITIES" {
                kind = value.to_owned();
            }
            continue;
        }
        if section == "PENDING" && code == 2 {
            section = value.to_owned();
            continue;
        }
        if section == "HEADER" {
            if code == 9 {
                key = value.to_owned();
            } else if key == "$INSUNITS" && code == 70 {
                units = value.parse().ok();
            }
            continue;
        }
        if !kind.is_empty()
            && let Ok(parsed) = value.parse()
        {
            values.insert(code, parsed);
        }
    }
    flush(&kind, &values, &mut counts, &mut points, &mut circles);
    if points.is_empty() {
        points.push([0.0, 0.0]);
    }
    let min_x = points.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let max_x = points
        .iter()
        .map(|p| p[0])
        .fold(f64::NEG_INFINITY, f64::max);
    let min_y = points.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
    let max_y = points
        .iter()
        .map(|p| p[1])
        .fold(f64::NEG_INFINITY, f64::max);
    let total: usize = counts.values().sum();
    Ok(
        json!({"path":path_text(path),"insunits":units,"entity_counts":counts,"entity_total":total,"x_range_mm":[number(min_x,4),number(max_x,4)],"y_range_mm":[number(min_y,4),number(max_y,4)],"circles":circles}),
    )
}

fn refs(text: &str) -> Vec<usize> {
    Regex::new(r"#(\d+)")
        .expect("static regex")
        .captures_iter(text)
        .filter_map(|c| c[1].parse().ok())
        .collect()
}
fn numbers(text: &str) -> Vec<f64> {
    Regex::new(r"[-+]?\d+\.?\d*(?:[eE][-+]?\d+)?")
        .expect("static regex")
        .find_iter(text)
        .filter_map(|m| m.as_str().parse().ok())
        .collect()
}
fn step_point(table: &HashMap<usize, (String, String)>, index: usize) -> Option<[f64; 3]> {
    let (kind, args) = table.get(&index)?;
    if kind != "CARTESIAN_POINT" {
        return None;
    }
    let values = numbers(args.split_once('(')?.1);
    Some([*values.first()?, *values.get(1)?, *values.get(2)?])
}
pub fn parse_step(path: &Path) -> Result<Value, BoardFailure> {
    let text = fs::read_to_string(path).map_err(input)?;
    let body = text
        .split_once("DATA;")
        .map(|(_, s)| s)
        .unwrap_or(&text)
        .split_once("ENDSEC;")
        .map(|(s, _)| s)
        .unwrap_or(&text);
    let expression =
        Regex::new(r"(?s)^#(\d+)\s*=\s*([A-Z0-9_]+)\s*\((.*)\)\s*$").expect("static regex");
    let mut table = HashMap::<usize, (String, String)>::new();
    let mut order = Vec::new();
    for chunk in body.split(';') {
        if let Some(c) = expression.captures(chunk.trim())
            && let Ok(id) = c[1].parse()
        {
            if !table.contains_key(&id) {
                order.push(id);
            }
            table.insert(id, (c[2].to_owned(), c[3].to_owned()));
        }
    }
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    let mut zs = Vec::new();
    let mut faces = 0;
    let mut edges = 0;
    let mut vertices = 0;
    let mut cylinders = Vec::new();
    for (kind, args) in order.iter().filter_map(|id| table.get(id)) {
        match kind.as_str() {
            "ADVANCED_FACE" => faces += 1,
            "EDGE_CURVE" => edges += 1,
            "VERTEX_POINT" => vertices += 1,
            _ => (),
        }
        if kind == "VERTEX_POINT"
            && let Some(index) = refs(args).first()
            && let Some(p) = step_point(&table, *index)
        {
            xs.push(p[0]);
            ys.push(p[1]);
            zs.push(p[2]);
        }
        if kind == "CYLINDRICAL_SURFACE" {
            let Some(index) = refs(args).first().copied() else {
                continue;
            };
            let Some((placement_kind, placement_args)) = table.get(&index) else {
                continue;
            };
            if placement_kind != "AXIS2_PLACEMENT_3D" {
                continue;
            }
            let Some(location_index) = refs(placement_args).first().copied() else {
                continue;
            };
            let Some(location) = step_point(&table, location_index) else {
                continue;
            };
            let Some(radius) = args
                .rsplit(',')
                .next()
                .and_then(|v| numbers(v).last().copied())
            else {
                continue;
            };
            cylinders.push(
                json!({"radius_mm":number(radius,4),"axis_point_mm":location.map(|v|number(v,4))}),
            );
        }
    }
    if xs.is_empty() {
        return Ok(
            json!({"path":path_text(path),"vertices":0,"topology":{"ADVANCED_FACE":faces,"EDGE_CURVE":edges,"VERTEX_POINT":vertices},"cylinders":cylinders}),
        );
    }
    let min = |values: &Vec<f64>| values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = |values: &Vec<f64>| values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let bbox_min = [
        number(min(&xs), 4),
        number(min(&ys), 4),
        number(min(&zs), 4),
    ];
    let bbox_max = [
        number(max(&xs), 4),
        number(max(&ys), 4),
        number(max(&zs), 4),
    ];
    let size = [
        number(max(&xs) - min(&xs), 4),
        number(max(&ys) - min(&ys), 4),
        number(max(&zs) - min(&zs), 4),
    ];
    Ok(
        json!({"path":path_text(path),"vertices":xs.len(),"topology":{"faces":faces,"edges":edges,"vertices":vertices},"bbox_min_mm":bbox_min,"bbox_max_mm":bbox_max,"size_mm":size,"thickness_mm":size[2],"cylinders":cylinders}),
    )
}

fn nearest(want: [f64; 2], candidates: &[[f64; 2]]) -> Option<([f64; 2], f64)> {
    candidates
        .iter()
        .map(|candidate| {
            (
                *candidate,
                ((candidate[0] - want[0]).powi(2) + (candidate[1] - want[1]).powi(2)).sqrt(),
            )
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
}
pub fn compare(
    frame: &Value,
    dxf: &Value,
    step: &Value,
    tolerance: f64,
    require_dxf_holes: bool,
) -> (Vec<Value>, f64) {
    let dxf_circles = dxf["circles"].as_array().cloned().unwrap_or_default();
    let step_cylinders = step["cylinders"].as_array().cloned().unwrap_or_default();
    let dxf_centers: Vec<[f64; 2]> = dxf_circles
        .iter()
        .filter_map(|c| vec2(&c["center_mm"]))
        .collect();
    let step_centers: Vec<[f64; 2]> = step_cylinders
        .iter()
        .filter_map(|c| vec2(&c["axis_point_mm"]))
        .collect();
    let mut rows = Vec::new();
    let mut worst: f64 = 0.0;
    for hole in frame["mounting_holes"].as_array().into_iter().flatten() {
        let Some(want) = vec2(&hole["origin_mm"]) else {
            continue;
        };
        let dxf_hit = nearest(want, &dxf_centers);
        let step_hit = nearest(want, &step_centers);
        let dxf_dia = dxf_hit.and_then(|(point, _)| {
            dxf_circles
                .iter()
                .find(|c| vec2(&c["center_mm"]) == Some(point))
                .and_then(|c| c["diameter_mm"].as_f64())
        });
        let step_dia = step_hit
            .and_then(|(point, _)| {
                step_cylinders
                    .iter()
                    .filter(|c| vec2(&c["axis_point_mm"]) == Some(point))
                    .filter_map(|c| c["radius_mm"].as_f64())
                    .min_by(f64::total_cmp)
            })
            .map(|r| 2.0 * r);
        let drill = hole["drill_mm"].as_f64();
        let dia_gap = dxf_dia
            .zip(drill.filter(|d| *d != 0.0))
            .map(|(a, b)| (a - b).abs());
        for gap in [dxf_hit.map(|(_, d)| d), step_hit.map(|(_, d)| d), dia_gap]
            .into_iter()
            .flatten()
        {
            worst = worst.max(gap);
        }
        let within = step_hit.is_some_and(|(_, g)| g <= tolerance)
            && (!require_dxf_holes
                || (dxf_hit.is_some_and(|(_, g)| g <= tolerance)
                    && dia_gap.is_none_or(|g| g <= tolerance)));
        rows.push(json!({"ref":hole["ref"],"origin_mm":[number(want[0],4),number(want[1],4)],"drill_mm":hole["drill_mm"],"dxf_center_mm":dxf_hit.map(|(p,_)|p),"dxf_diameter_mm":dxf_dia,"dxf_delta_mm":dxf_hit.map(|(_,g)|number(g,6)),"step_axis_mm":step_hit.map(|(p,_)|p),"step_diameter_mm":step_dia.map(|d|number(d,6)),"step_delta_mm":step_hit.map(|(_,g)|number(g,6)),"within_tolerance":within}));
    }
    (rows, number(worst, 6))
}

fn drc(path: &Path) -> Result<(String, Option<i64>, Value), BoardFailure> {
    let raw = fs::read(path).map_err(input)?;
    let sha = digest_bytes(&raw);
    let data: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let schema = data
        .get("$schema")
        .or_else(|| data.get("schema_version"))
        .cloned()
        .unwrap_or(Value::Null);
    let details = json!({"schema":schema,"sha256":sha});
    if !data.is_object() {
        return Ok(("unrecognised".to_owned(), None, details));
    }
    if data["schema_version"] == "verdict.v1"
        || (data.get("verdict").is_some() && data["metadata"].is_object())
    {
        return Ok(("envelope".to_owned(), None, details));
    }
    let count = if let Some(list) = data["violations"].as_array() {
        Some(
            (list.len()
                + data["unconnected_items"]
                    .as_array()
                    .map(Vec::len)
                    .unwrap_or(0)) as i64,
        )
    } else {
        data["violations"]
            .as_i64()
            .map(|n| n + data["unconnected_items"].as_i64().unwrap_or(0))
    };
    let verdict = match count {
        None => "unrecognised",
        Some(n) if n == 0 && data["success"] != false => "clean",
        Some(_) => "violations",
    };
    Ok((verdict.to_owned(), count, details))
}

#[derive(Clone)]
pub struct HandoffOptions {
    pub project: Option<PathBuf>,
    pub step: Option<PathBuf>,
    pub dxf: Option<PathBuf>,
    pub frame_summary: Option<PathBuf>,
    pub drc_report: Option<PathBuf>,
    pub out: Option<PathBuf>,
    pub copy_dir: Option<PathBuf>,
    pub no_copy: bool,
    pub allow_outline_only: bool,
    pub tolerance: f64,
    pub verify_reexport: Option<PathBuf>,
    pub dry_run: bool,
    pub force: bool,
}

pub fn verify_reexport(recorded: &Path, fresh: &Path) -> Result<Value, BoardFailure> {
    for (path, field) in [(recorded, "--step"), (fresh, "--verify-reexport")] {
        if !path.is_file() {
            let mut e = fail(
                "missing_file",
                format!("No STEP file at {}", path.display()),
                2,
            );
            e.field = Some(field);
            return Err(e);
        }
    }
    let (left, ln) = canonical_step(recorded)?;
    let (right, rn) = canonical_step(fresh)?;
    let recorded_raw = digest(recorded).map_err(input)?;
    let fresh_raw = digest(fresh).map_err(input)?;
    let payload = json!({"comparison":"step-reexport","format":"board-handoff/1","canonical_excludes":CANONICAL_EXCLUDES,"header_entities_removed":[ln,rn],
       "recorded":{"path":path_text(recorded),"sha256":recorded_raw,"canonical_sha256":left,"size_mm":parse_step(recorded)?["size_mm"]},
       "reexported":{"path":path_text(fresh),"sha256":fresh_raw,"canonical_sha256":right,"size_mm":parse_step(fresh)?["size_mm"]},
       "geometry_unchanged":left==right,"raw_sha256_equal":recorded_raw==fresh_raw});
    if ln == 0 || rn == 0 {
        let mut e = fail(
            "not_a_kicad_step",
            "At least one file carries no HEADER FILE_NAME(...); entity, so its canonical hash is its raw hash and this comparison proves nothing about a kicad-cli re-export.",
            2,
        );
        e.field = Some("--verify-reexport");
        e.payload = Box::new(payload);
        return Err(e);
    }
    if left != right {
        let mut e = fail(
            "geometry_changed",
            "The canonical hashes differ, so the board itself changed since the recorded export — the enclosure was mated to the old geometry.",
            1,
        );
        e.field = Some("--verify-reexport");
        e.payload = Box::new(payload);
        return Err(e);
    }
    Ok(payload)
}

pub fn handoff(options: &HandoffOptions) -> Result<Value, BoardFailure> {
    let project = options.project.as_ref().ok_or_else(|| {
        let mut e = fail("missing_argument", "Give one project directory.", 2);
        e.field = Some("project");
        e
    })?;
    let project = project.canonicalize().map_err(|_| {
        let mut e = fail(
            "missing_file",
            format!("Not a directory: {}", project.display()),
            2,
        );
        e.field = Some("project");
        e
    })?;
    if !project.is_dir() {
        return Err(fail(
            "missing_file",
            format!("Not a directory: {}", project.display()),
            2,
        ));
    }
    let flat = project.file_name().unwrap().to_string_lossy().to_string();
    let step = options
        .step
        .clone()
        .unwrap_or_else(|| project.join(format!("output/{flat}.step")));
    if let Some(fresh) = &options.verify_reexport {
        return verify_reexport(&step, fresh);
    }
    let dxf = options
        .dxf
        .clone()
        .unwrap_or_else(|| project.join(format!("output/{flat}-Edge_Cuts.dxf")));
    let frame = options
        .frame_summary
        .clone()
        .unwrap_or_else(|| project.join("output/frame-summary.json"));
    for (path, field) in [
        (&step, "--step"),
        (&dxf, "--dxf"),
        (&frame, "--frame-summary"),
    ] {
        if !path.is_file() {
            let mut e = fail(
                "missing_file",
                format!("Missing input: {}", path.display()),
                2,
            );
            e.field = Some(field);
            return Err(e);
        }
    }
    let drc_path=options.drc_report.as_ref().ok_or_else(||{let mut e=fail("missing_argument","Pass the DRC report you read with --drc-report. The record this writes is the enclosure's precondition, and a record with no DRC cannot say whether the board was checked.",2);e.field=Some("--drc-report");e})?;
    if !drc_path.is_file() {
        let mut e = fail(
            "missing_file",
            format!("Missing DRC report: {}", drc_path.display()),
            2,
        );
        e.field = Some("--drc-report");
        return Err(e);
    }
    if !options.tolerance.is_finite() || options.tolerance <= 0.0 {
        return Err(fail(
            "invalid_arguments",
            "--tolerance must be finite and positive",
            2,
        ));
    }
    let summary: Value =
        serde_json::from_slice(&fs::read(&frame).map_err(input)?).map_err(input)?;
    let dxf_data = parse_dxf(&dxf)?;
    let step_data = parse_step(&step)?;
    let require_dxf_holes =
        !(options.allow_outline_only && dxf_data["circles"].as_array().is_some_and(Vec::is_empty));
    let (rows, worst) = compare(
        &summary,
        &dxf_data,
        &step_data,
        options.tolerance,
        require_dxf_holes,
    );
    let dxf_origin = dxf_data["x_range_mm"][0]
        .as_f64()
        .is_some_and(|x| x.abs() <= 0.005)
        && dxf_data["y_range_mm"][0]
            .as_f64()
            .is_some_and(|y| y.abs() <= 0.005);
    let step_origin = step_data["bbox_min_mm"].as_array().is_some_and(|p| {
        p.iter()
            .all(|v| v.as_f64().is_some_and(|n| n.abs() <= 0.005))
    });
    let mut failures = Vec::<String>::new();
    if dxf_data["insunits"] != 4 {
        failures.push(format!(
            "DXF $INSUNITS is {}, not 4 (mm) — pass --output-units mm",
            dxf_data["insunits"]
        ));
    }
    let outline = dxf_data["entity_counts"]["LINE"].as_u64().unwrap_or(0)
        + dxf_data["entity_counts"]["ARC"].as_u64().unwrap_or(0);
    if outline == 0 {
        failures.push("the DXF carries no LINE or ARC entity: kicad-cli exits 0 after plotting an empty layer, so gate on geometry, not on status".to_owned());
    }
    if step_data["vertices"].as_u64().unwrap_or(0) == 0 {
        failures.push("the STEP carries no VERTEX_POINT: it contains no solid".to_owned());
    }
    if !dxf_origin {
        failures.push(format!(
            "DXF starts at {},{}, not 0,0 — export it with --use-drill-origin",
            dxf_data["x_range_mm"][0], dxf_data["y_range_mm"][0]
        ));
    }
    if !step_origin {
        failures.push(format!(
            "STEP bbox min corner is {}, not 0,0,0 — export it with --drill-origin",
            step_data["bbox_min_mm"]
        ));
    }
    if rows.is_empty() {
        failures.push("frame-summary.json lists no mounting_holes to match".to_owned());
    }
    if require_dxf_holes
        && !rows.is_empty()
        && dxf_data["circles"].as_array().is_some_and(Vec::is_empty)
    {
        failures.push("the DXF carries no CIRCLE entity, so the holes can be checked in one file only — re-export without --drill-shape-opt 0, or pass --allow-outline-only and accept a STEP-only round trip".to_owned());
    }
    let bad: Vec<Value> = rows
        .iter()
        .filter(|row| row["within_tolerance"] != true)
        .map(|row| row["ref"].clone())
        .collect();
    if !bad.is_empty() {
        failures.push(format!(
            "hole(s) {bad:?} do not come back within {} mm in both exports",
            options.tolerance
        ));
    }
    let (verdict, count, details) = drc(drc_path)?;
    let drc_value = json!({"path":path_text(drc_path),"verdict":verdict,"violations":count,"schema":details["schema"],"sha256":details["sha256"]});
    match verdict.as_str(){
       "envelope"=>failures.push(format!("{} is the `verdict.v1` envelope, not the DRC report: pass the file it summarises — output/drc_report.json, whose $schema is drc.v1 and whose `violations` is a list",drc_path.display())),
       "unrecognised"=>failures.push(format!("DRC report {} is in no shape this parser reads. Accepted: a drc.v1 report whose `violations` is a list (server `kicad`, or `kicad-cli pcb drc --format json`), or server `kicad_pcbnew`'s {{\"success\": true, \"violations\": 0}}",drc_path.display())),
       "clean"=>(),_=>failures.push(format!("DRC report {} is not clean ({verdict}, {})",drc_path.display(),count.unwrap_or(0))),
    }
    let (canonical, removed) = canonical_step(&step)?;
    if removed == 0 {
        failures.push(format!("{} carries no HEADER FILE_NAME(...); entity, so the canonical geometry hash is the raw file hash and cannot survive a re-export — this is not a file kicad-cli wrote",step.display()));
    }
    let planned_copy = if options.no_copy {
        None
    } else {
        Some(
            options
                .copy_dir
                .clone()
                .unwrap_or_else(|| std::env::temp_dir().join(&flat)),
        )
    };
    let mut copied = Vec::new();
    let out = options
        .out
        .clone()
        .unwrap_or_else(|| project.join("output/board_handoff.json"));
    if !options.dry_run && out.exists() && !options.force {
        return Err(fail(
            "output_exists",
            format!("Refusing to overwrite {} without --force", out.display()),
            5,
        ));
    }
    if !options.dry_run
        && let Some(directory) = &planned_copy
    {
        fs::create_dir_all(directory).map_err(input)?;
        for source in [&step, &dxf] {
            let target = directory.join(source.file_name().unwrap());
            if target.exists() && !options.force {
                return Err(fail(
                    "output_exists",
                    format!("Refusing to overwrite {} without --force", target.display()),
                    5,
                ));
            }
            fs::copy(source, &target).map_err(input)?;
            copied.push(path_text(&target));
        }
    }
    let epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.parse::<i64>().ok());
    let now = epoch
        .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
        .unwrap_or_else(Utc::now)
        .format("%Y-%m-%dT%H:%M:%S+00:00")
        .to_string();
    let mut record = json!({"format":"board-handoff/1","generated_by":"3dp board handoff","generated_utc":now,"project":path_text(&project),"flat_name":flat,"tolerance_mm":options.tolerance,
     "artifacts":{"step":{"path":path_text(&step),"sha256":digest(&step).map_err(input)?,"canonical_sha256":canonical,"canonical_excludes":CANONICAL_EXCLUDES,"byte_reproducible":false,"bytes":fs::metadata(&step).map_err(input)?.len()},
     "dxf":{"path":path_text(&dxf),"sha256":digest(&dxf).map_err(input)?,"byte_reproducible":true,"bytes":fs::metadata(&dxf).map_err(input)?.len()},"frame_summary":{"path":path_text(&frame),"sha256":digest(&frame).map_err(input)?}},
     "readable_by_build123d":copied,"board":{"thickness_mm":step_data["thickness_mm"],"size_mm":step_data["size_mm"],"dxf_x_range_mm":dxf_data["x_range_mm"],"dxf_y_range_mm":dxf_data["y_range_mm"],"dxf_entity_counts":dxf_data["entity_counts"]},
     "round_trip_source":if require_dxf_holes{"dxf+step"}else{"step-only"},"mounting_holes":rows,"worst_delta_mm":worst,"drc":drc_value,"origin_correct":dxf_origin&&step_origin,"round_trip_ok":failures.is_empty(),"failures":failures});
    if !options.dry_run {
        fs::create_dir_all(out.parent().unwrap()).map_err(input)?;
        if options.force && out.exists() {
            fs::remove_file(&out).map_err(input)?;
        }
        write_json(&out, &record).map_err(input)?;
    }
    record.as_object_mut().unwrap().remove("generated_utc");
    record["dry_run"] = json!(options.dry_run);
    record["written_to"] = if options.dry_run {
        Value::Null
    } else {
        json!(path_text(&out))
    };
    record["copy_dir"] = planned_copy
        .as_ref()
        .map(|p| json!(path_text(p)))
        .unwrap_or(Value::Null);
    if record["round_trip_ok"] != true {
        let count = record["failures"].as_array().unwrap().len();
        let mut e = fail(
            "gate_failed",
            format!(
                "{count} handoff check(s) failed; this board is not ready for an enclosure. The failing checks are in this envelope under `failures`."
            ),
            1,
        );
        e.payload = Box::new(record);
        return Err(e);
    }
    Ok(record)
}

#[derive(Clone)]
pub struct FrameOptions {
    pub pcb: PathBuf,
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub place_at: String,
    pub origin: String,
    pub grid_origin: String,
    pub line_width: f64,
    pub mounting_holes: String,
    pub hole_diameter: f64,
    pub hole_inset: Option<f64>,
    pub hole_pad: f64,
    pub replace: bool,
    pub dry_run: bool,
    pub interpreter: Option<PathBuf>,
    pub timeout: f64,
}
pub fn frame(options: &FrameOptions) -> Result<Value, BoardFailure> {
    if !options.timeout.is_finite() || options.timeout <= 0.0 {
        return Err(fail(
            "invalid_arguments",
            "--timeout must be finite and positive",
            2,
        ));
    }
    let root = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let script = std::env::var_os("THREEDP_SHARED")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("plugin/skills/_shared"))
        .join("scripts/kicad_board_frame.py");
    let interpreter = options
        .interpreter
        .clone()
        .or_else(|| std::env::var_os("THREEDP_SYSTEM_PYTHON").map(PathBuf::from))
        .unwrap_or_else(|| {
            PathBuf::from(if cfg!(windows) {
                "python"
            } else {
                "/usr/bin/python3"
            })
        });
    if !interpreter.is_file() {
        return Err(fail(
            "environment_unavailable",
            format!("No interpreter at {}", interpreter.display()),
            3,
        ));
    }
    if !script.is_file() {
        return Err(fail(
            "environment_unavailable",
            format!("No frame engine at {}", script.display()),
            3,
        ));
    }
    if !options.pcb.is_file() {
        let mut e = fail(
            "missing_file",
            format!("No board file at {}", options.pcb.display()),
            2,
        );
        e.field = Some("pcb");
        return Err(e);
    }
    let pcb = options.pcb.canonicalize().map_err(input)?;
    let mut argv = vec![
        path_text(&script),
        path_text(&pcb),
        "--width".to_owned(),
        format!("{:?}", options.width),
        "--height".to_owned(),
        format!("{:?}", options.height),
    ];
    for (flag, value) in [
        ("--radius", format!("{:?}", options.radius)),
        ("--place-at", options.place_at.clone()),
        ("--origin", options.origin.clone()),
        ("--grid-origin", options.grid_origin.clone()),
        ("--line-width", format!("{:?}", options.line_width)),
        ("--mounting-holes", options.mounting_holes.clone()),
        ("--hole-diameter", format!("{:?}", options.hole_diameter)),
    ] {
        argv.push(flag.to_owned());
        argv.push(value);
    }
    if let Some(inset) = options.hole_inset {
        argv.push("--hole-inset".to_owned());
        argv.push(format!("{:?}", inset));
    }
    argv.push("--hole-pad".to_owned());
    argv.push(format!("{:?}", options.hole_pad));
    if options.replace {
        argv.push("--replace".to_owned());
    }
    if options.dry_run {
        argv.push("--dry-run".to_owned());
    }
    let base = std::env::temp_dir().join(format!("3dp-rs-board-frame-{}", uuid::Uuid::new_v4()));
    let stdout = base.with_extension("out");
    let stderr = base.with_extension("err");
    let result = (|| {
        let out = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&stdout)
            .map_err(input)?;
        let err = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&stderr)
            .map_err(input)?;
        let mut process = Command::new(&interpreter)
            .args(&argv)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| fail("environment_unavailable", e.to_string(), 3))?;
        let deadline = Instant::now() + Duration::from_secs_f64(options.timeout);
        let exit = loop {
            if let Some(status) = process.try_wait().map_err(input)? {
                break status.code().unwrap_or(4);
            }
            if Instant::now() > deadline {
                let _ = process.kill();
                let _ = process.wait();
                return Err(fail(
                    "engine_timeout",
                    format!(
                        "{} did not finish within {} s.",
                        script.file_name().unwrap().to_string_lossy(),
                        options.timeout
                    ),
                    4,
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let err = fs::read_to_string(&stderr).map_err(input)?;
        if !err.is_empty() {
            eprint!("{err}");
        }
        let output = fs::read_to_string(&stdout).map_err(input)?;
        let mut stream = serde_json::Deserializer::from_str(&output).into_iter::<Value>();
        let child: Value = stream
            .next()
            .transpose()
            .map_err(|_| {
                fail(
                    "engine_output_unreadable",
                    format!(
                        "{} exited {exit} and its stdout is not JSON: {:?}",
                        script.display(),
                        output.chars().take(400).collect::<String>()
                    ),
                    4,
                )
            })?
            .ok_or_else(|| {
                fail(
                    "engine_output_unreadable",
                    "The frame engine emitted no JSON",
                    4,
                )
            })?;
        let trailing = output[stream.byte_offset()..].trim();
        if !trailing.is_empty() {
            let recognised = trailing.lines().all(|line| line.starts_with("swig/python detected a memory leak of type 'PCB_SHAPE *', no destructor found."));
            if !recognised {
                return Err(fail(
                    "engine_output_unreadable",
                    format!(
                        "{} emitted unexpected text after JSON: {:?}",
                        script.display(),
                        trailing.chars().take(400).collect::<String>()
                    ),
                    4,
                ));
            }
            eprintln!("{trailing}");
        }
        let mut payload = child.as_object().cloned().unwrap_or_else(|| {
            serde_json::Map::from_iter([("engine_output".to_owned(), child.clone())])
        });
        let reserved = [
            "schema",
            "contract_version",
            "command",
            "ok",
            "error",
            "warnings",
            "recovery",
            "meta",
        ];
        let mut held = serde_json::Map::new();
        for key in reserved {
            if let Some(value) = payload.remove(key) {
                held.insert(key.to_owned(), value);
            }
        }
        if !held.is_empty() {
            payload.insert("child_document".to_owned(), Value::Object(held));
        }
        payload.insert("engine".to_owned(),json!({"interpreter":path_text(&interpreter),"script":path_text(&script),"exit_code":exit,"argv":std::iter::once(path_text(&interpreter)).chain(argv.iter().cloned()).collect::<Vec<_>>(),"stderr_lines":err.lines().count()}));
        let payload = Value::Object(payload);
        let (mapped, code) = match exit {
            0 => (0, ""),
            2 => (2, "refused"),
            3 => (2, "invalid_geometry"),
            4 if child["message"]
                .as_str()
                .is_some_and(|m| m.contains("cannot import pcbnew")) =>
            {
                (3, "environment_unavailable")
            }
            _ => (4, "engine_failed"),
        };
        if mapped != 0 {
            let mut e = fail(
                code,
                child["message"]
                    .as_str()
                    .unwrap_or("kicad_board_frame.py failed"),
                mapped,
            );
            e.payload = Box::new(payload);
            return Err(e);
        }
        Ok(payload)
    })();
    let _ = fs::remove_file(stdout);
    let _ = fs::remove_file(stderr);
    result
}

pub fn self_test() -> Result<Value, BoardFailure> {
    let root = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code))?;
    let baseline = root.join("plugin/skills/_shared/examples/kicad-frame");
    let dxf_path = baseline.join("kf-test-board-Edge_Cuts.dxf");
    let step_path = baseline.join("kf-test-board.step");
    let frame_path = baseline.join("frame-summary.json");
    let dxf = parse_dxf(&dxf_path)?;
    let step = parse_step(&step_path)?;
    let frame: Value =
        serde_json::from_slice(&fs::read(&frame_path).map_err(input)?).map_err(input)?;
    let (rows, worst) = compare(&frame, &dxf, &step, 0.005, true);
    let mut failed = Vec::new();
    let mut checks = 0;
    let mut check = |name: &str, passed: bool| {
        checks += 1;
        if !passed {
            failed.push(name.to_owned());
        }
    };
    check("dxf $INSUNITS", dxf["insunits"] == 4);
    check("dxf entities", dxf["entity_total"] == 12);
    check(
        "dxf counts",
        dxf["entity_counts"] == json!({"LINE":4,"ARC":4,"CIRCLE":4}),
    );
    check("dxf x range", dxf["x_range_mm"] == json!([0.0, 60.0]));
    check("dxf y range", dxf["y_range_mm"] == json!([0.0, 40.0]));
    check(
        "step bbox min",
        step["bbox_min_mm"] == json!([0.0, 0.0, 0.0]),
    );
    check(
        "step topology",
        step["topology"] == json!({"faces":14,"edges":36,"vertices":24}),
    );
    check("step size", step["size_mm"] == json!([60.0, 40.0, 1.51]));
    check("step thickness", step["thickness_mm"] == 1.51);
    check(
        "holes matched",
        rows.iter()
            .filter(|r| r["within_tolerance"] == true)
            .count()
            == 4,
    );
    check("worst delta under tolerance", worst <= 0.005);
    check(
        "dxf drill diameter",
        dxf["circles"]
            .as_array()
            .is_some_and(|items| items.iter().all(|c| c["diameter_mm"] == 3.199998)),
    );
    let text = fs::read_to_string(&step_path).map_err(input)?;
    let early = text.replace("2026-09-14T23:25:38", "2031-01-01T00:00:00");
    let late = text.replace("2026-09-14T23:25:38", "2032-01-01T00:00:00");
    let temp = std::env::temp_dir().join(format!("3dp-board-selftest-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&temp).map_err(input)?;
    let first = temp.join("first.step");
    let second = temp.join("second.step");
    fs::write(&first, &early).map_err(input)?;
    fs::write(&second, &late).map_err(input)?;
    let (first_canonical, first_removed) = canonical_step(&first)?;
    let (second_canonical, second_removed) = canonical_step(&second)?;
    check(
        "different raw hashes",
        digest_bytes(early.as_bytes()) != digest_bytes(late.as_bytes()),
    );
    check(
        "equal canonical hashes",
        first_canonical == second_canonical,
    );
    check(
        "header entities removed",
        first_removed == 1 && second_removed == 1,
    );
    check(
        "reexport geometry unchanged",
        verify_reexport(&first, &second).is_ok(),
    );
    check(
        "data remains in canonical digest",
        first_canonical != digest_bytes(b""),
    );
    let (baseline_hash, baseline_removed) = canonical_step(&step_path)?;
    check("baseline header", baseline_removed == 1);
    check(
        "baseline canonical differs from raw",
        baseline_hash != digest(&step_path).map_err(input)?,
    );
    let _ = fs::remove_dir_all(temp);
    Ok(json!({"self_test":{"checks":checks,"failed":failed},"baseline":path_text(&baseline)}))
}
