//! Located feedback from an existing offline QIDI slice of a checked export, mapped back to
//! named features (`3dp model feedback`).
//!
//! Inputs are bound by hash: the checked export record (mesh + feature map, via the existing
//! export reader) and the slice attempt's own record, summary, G-code and output 3MF, whose
//! input model hash must equal the exported mesh. The model-to-plate transform is read from
//! the slice's 3MF build item and proven against the sliced outer walls before anything is
//! mapped. Findings are computed here from the G-code and the exported mesh: thin walls
//! (FM09 on the exported triangles, cross-checked against the layer's model beads), floating
//! islands, overhangs (mesh patches plus QIDI's typed overhang beads) and support contacts.
//! Slicer-predicted contact is not physical breakage, and a finding list is not printability.
pub mod analyse;
pub mod features;
pub mod gcode;
pub mod grid;
pub mod mesh;
pub mod placement;
pub mod thin;
pub mod width;

use super::adapters::export::codec::{self, CodecFormat, CodecLimits};
use super::adapters::export::read::{ReadLimits, read_export};
use super::mesh::{ModelError, ModelResult};
use crate::evidence::{self, Artifact};
use analyse::{Finding, Kind};
use features::{FeatureInfo, FeatureTable, r4};
use mesh::{FaceIndex, LayerBuckets, Tri};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub const SCHEMA: &str = "3dp/model-feedback/1";

pub struct FeedbackOptions {
    pub document: PathBuf,
    pub export: String,
    pub slice: PathBuf,
    pub fragile: Vec<String>,
    pub output: PathBuf,
    pub policy: Option<PathBuf>,
}

fn fail(code: &str, field: &str, message: impl Into<String>, exit: i32, hint: &str) -> ModelError {
    let mut e = ModelError::new(code, message, exit);
    e.field = Some(field.into());
    e.hint = hint.into();
    e
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    fail(
        "feedback_invalid_input",
        field,
        message,
        2,
        "Name an existing checked export (--document, --export eNNNN) and the QIDI slice attempt directory made from that export's exact mesh.",
    )
}
fn mismatch(field: &str, message: impl Into<String>) -> ModelError {
    fail(
        "feedback_input_mismatch",
        field,
        message,
        5,
        "Slice the exact exported mesh (exports/eNNNN/model.*) with `3dp slice --route qidi`, then run feedback on that attempt; changed or foreign artifacts are refused.",
    )
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub min_wall_line_widths: f64,
    pub thin_probe_line_widths: f64,
    pub thin_agreement_tolerance_mm: f64,
    pub thin_max_samples: usize,
    pub thin_max_component_queries: usize,
    pub thin_cluster_link_mm: f64,
    pub thin_window_line_widths: f64,
    pub thin_gcode_absent_coverage: f64,
    pub thin_gcode_partial_coverage: f64,
    pub thin_gcode_max_abs_normal_z: f64,
    pub thin_max_elapsed_s: u64,
    pub thin_artefact_max_mm: f64,
    pub thin_artefact_sheet_max_angle_deg: f64,
    pub thin_width_scan_line_widths: f64,
    pub thin_width_step_mm: f64,
    pub overhang_min_from_vertical_deg: f64,
    pub overhang_min_patch_area_mm2: f64,
    pub overhang_bed_exclusion_mm: f64,
    pub island_xy_tolerance_line_widths: f64,
    pub island_min_area_mm2: f64,
    pub contact_xy_tolerance_mm: f64,
    pub contact_z_tolerance_mm: f64,
    pub contact_min_area_mm2: f64,
    pub contact_link_layers: usize,
    pub raster_cell_mm: f64,
    pub face_index_cell_mm: f64,
    pub face_search_radius_mm: f64,
    pub mapping_points_per_finding: usize,
    pub placement_proof_layers: usize,
    pub placement_samples_per_layer: usize,
    pub placement_search_mm: f64,
    pub placement_p95_line_widths: f64,
    pub placement_median_line_widths: f64,
    pub placement_extent_line_widths: f64,
    pub placement_bed_z_tolerance_mm: f64,
    pub max_gcode_bytes: u64,
    pub max_gcode_lines: usize,
    pub max_segments: usize,
    pub max_layers: usize,
    pub max_raster_cells: usize,
    pub max_index_entries: usize,
    pub max_elapsed_s: u64,
    pub max_findings_per_kind: usize,
    pub reply_findings: usize,
}

impl Profile {
    fn validate(&self) -> ModelResult<()> {
        let positive = [
            ("min_wall_line_widths", self.min_wall_line_widths),
            ("thin_probe_line_widths", self.thin_probe_line_widths),
            ("thin_agreement_tolerance_mm", self.thin_agreement_tolerance_mm),
            ("thin_cluster_link_mm", self.thin_cluster_link_mm),
            ("thin_window_line_widths", self.thin_window_line_widths),
            ("thin_width_scan_line_widths", self.thin_width_scan_line_widths),
            ("thin_width_step_mm", self.thin_width_step_mm),
            ("overhang_min_from_vertical_deg", self.overhang_min_from_vertical_deg),
            ("island_xy_tolerance_line_widths", self.island_xy_tolerance_line_widths),
            ("raster_cell_mm", self.raster_cell_mm),
            ("face_index_cell_mm", self.face_index_cell_mm),
            ("face_search_radius_mm", self.face_search_radius_mm),
            ("placement_search_mm", self.placement_search_mm),
            ("placement_p95_line_widths", self.placement_p95_line_widths),
            ("placement_median_line_widths", self.placement_median_line_widths),
            ("placement_extent_line_widths", self.placement_extent_line_widths),
            ("placement_bed_z_tolerance_mm", self.placement_bed_z_tolerance_mm),
        ];
        for (k, v) in positive {
            if !v.is_finite() || v <= 0.0 {
                return Err(invalid(k, format!("model_feedback.{k} must be finite and positive")));
            }
        }
        let nonneg = [
            ("thin_gcode_absent_coverage", self.thin_gcode_absent_coverage),
            ("thin_gcode_partial_coverage", self.thin_gcode_partial_coverage),
            ("thin_gcode_max_abs_normal_z", self.thin_gcode_max_abs_normal_z),
            ("overhang_min_patch_area_mm2", self.overhang_min_patch_area_mm2),
            ("overhang_bed_exclusion_mm", self.overhang_bed_exclusion_mm),
            ("island_min_area_mm2", self.island_min_area_mm2),
            ("contact_xy_tolerance_mm", self.contact_xy_tolerance_mm),
            ("contact_z_tolerance_mm", self.contact_z_tolerance_mm),
            ("contact_min_area_mm2", self.contact_min_area_mm2),
        ];
        for (k, v) in nonneg {
            if !v.is_finite() || v < 0.0 {
                return Err(invalid(k, format!("model_feedback.{k} must be finite and nonnegative")));
            }
        }
        let counts = [
            ("thin_max_samples", self.thin_max_samples),
            ("thin_max_component_queries", self.thin_max_component_queries),
            ("contact_link_layers", self.contact_link_layers),
            ("mapping_points_per_finding", self.mapping_points_per_finding),
            ("placement_proof_layers", self.placement_proof_layers),
            ("placement_samples_per_layer", self.placement_samples_per_layer),
            ("max_gcode_lines", self.max_gcode_lines),
            ("max_segments", self.max_segments),
            ("max_layers", self.max_layers),
            ("max_raster_cells", self.max_raster_cells),
            ("max_index_entries", self.max_index_entries),
            ("max_findings_per_kind", self.max_findings_per_kind),
        ];
        for (k, v) in counts {
            if v == 0 {
                return Err(invalid(k, format!("model_feedback.{k} must be positive")));
            }
        }
        crate::modeller::measure::artefact::ArtefactRule {
            max_mm: self.thin_artefact_max_mm,
            sheet_max_angle_deg: self.thin_artefact_sheet_max_angle_deg,
        }
        .validate()
        .map_err(|e| invalid("thin_artefact_max_mm", format!("model_feedback: {e}")))?;
        if self.thin_width_step_mm > 0.1 * self.thin_width_scan_line_widths {
            return Err(invalid("thin_width_step_mm", "model_feedback.thin_width_step_mm must be well below the scan half-length"));
        }
        if self.max_gcode_lines > 5_000_000 {
            return Err(invalid("max_gcode_lines", "The shared G-code parser accepts at most 5000000 lines"));
        }
        if self.max_gcode_bytes == 0 || self.max_elapsed_s == 0 || self.thin_max_elapsed_s == 0 {
            return Err(invalid("max_elapsed_s", "Byte and time budgets must be positive"));
        }
        Ok(())
    }
}

fn load_profile(explicit: Option<&Path>) -> ModelResult<(Profile, Artifact)> {
    let path = match explicit {
        Some(p) => p.to_path_buf(),
        None => crate::repository::root()
            .map_err(|e| fail("environment_unavailable", "policy", e.message, 3, "Run from the 3dp checkout or set THREEDP_ROOT."))?
            .join("profiles/thresholds-default.toml"),
    };
    let text = fs::read_to_string(&path).map_err(|e| {
        fail("environment_unavailable", "policy", format!("{}: {e}", path.display()), 3, "The model_feedback thresholds live in profiles/thresholds-default.toml.")
    })?;
    let table: toml::Value = toml::from_str(&text).map_err(|e| invalid("policy", format!("{}: {e}", path.display())))?;
    let section = table.get("model_feedback").ok_or_else(|| {
        fail("environment_unavailable", "policy", format!("{} has no [model_feedback] section", path.display()), 3, "Restore the model_feedback thresholds.")
    })?;
    let profile: Profile = section
        .clone()
        .try_into()
        .map_err(|e: toml::de::Error| invalid("policy", format!("[model_feedback]: {e}")))?;
    profile.validate()?;
    Ok((
        profile,
        Artifact {
            sha256: evidence::digest_bytes(text.as_bytes()),
            path,
        },
    ))
}

fn read_capped(path: &Path, cap: u64, field: &str) -> ModelResult<Vec<u8>> {
    let meta = fs::metadata(path).map_err(|e| invalid(field, format!("{}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(invalid(field, format!("{} is not a regular file", path.display())));
    }
    if meta.len() > cap {
        return Err(fail(
            "feedback_budget_exceeded",
            field,
            format!("{} is {} bytes, above the {cap}-byte budget", path.display(), meta.len()),
            2,
            "Raise the model_feedback byte budget explicitly if this input is intended.",
        ));
    }
    fs::read(path).map_err(|e| invalid(field, format!("{}: {e}", path.display())))
}

fn json_file(path: &Path, field: &str) -> ModelResult<(Value, String)> {
    let bytes = read_capped(path, 64 * 1024 * 1024, field)?;
    let value = serde_json::from_slice(&bytes).map_err(|e| invalid(field, format!("{}: {e}", path.display())))?;
    Ok((value, evidence::digest_bytes(&bytes)))
}

fn member_of(attempt: &Path, recorded: &Value, field: &str) -> ModelResult<(PathBuf, String)> {
    let path = recorded["path"].as_str().ok_or_else(|| invalid(field, format!("slice record lacks {field}.path")))?;
    let sha = recorded["sha256"].as_str().ok_or_else(|| invalid(field, format!("slice record lacks {field}.sha256")))?;
    let name = Path::new(path).file_name().ok_or_else(|| invalid(field, "empty artifact path"))?;
    Ok((attempt.join(name), sha.to_owned()))
}

fn check_sha(bytes: &[u8], expected: &str, field: &str, path: &Path) -> ModelResult<String> {
    let actual = evidence::digest_bytes(bytes);
    if actual != expected {
        return Err(mismatch(
            field,
            format!("{} has sha256 {actual}, but its record binds {expected}", path.display()),
        ));
    }
    Ok(actual)
}

fn peak_rss_bytes() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmHWM:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

struct Slice {
    attempt: PathBuf,
    record_sha: String,
    gcode: (PathBuf, Vec<u8>, String),
    threemf: (PathBuf, Vec<u8>, String),
    record: Value,
}

fn bind_slice(slice: &Path, mesh_sha: &str, profile: &Profile) -> ModelResult<Slice> {
    let (attempt, named) = if slice.is_dir() {
        (slice.to_path_buf(), None)
    } else if slice.is_file() {
        let parent = slice.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        (parent.to_path_buf(), slice.file_name().map(|n| n.to_owned()))
    } else {
        return Err(invalid("slice", format!("{} is neither a slice attempt directory nor its G-code", slice.display())));
    };
    let record_path = attempt.join("slice-record.json");
    if !record_path.is_file() {
        return Err(invalid("slice", format!("{} has no slice-record.json; feedback needs a `3dp slice` attempt", attempt.display())));
    }
    let (record, record_sha) = json_file(&record_path, "slice")?;
    if record["schema"] != "3dp/1" || record["command"] != "slice" || record["ok"] != true {
        return Err(invalid("slice", "slice-record.json is not a successful 3dp slice record"));
    }
    if record["route"] != "qidi_studio" {
        return Err(invalid(
            "slice",
            format!("feedback reads QIDI Studio's placement; this attempt used route {}", record["route"]),
        ));
    }
    let recorded_model = record["model"]["sha256"].as_str().unwrap_or("");
    if recorded_model != mesh_sha {
        return Err(mismatch(
            "slice",
            format!("the slice's input model sha256 is {recorded_model}, but the export mesh is {mesh_sha}"),
        ));
    }
    let (summary_path, summary_sha) = member_of(&attempt, &record["summary"], "summary")?;
    let summary_bytes = read_capped(&summary_path, 16 * 1024 * 1024, "slice")?;
    check_sha(&summary_bytes, &summary_sha, "slice", &summary_path)?;
    let summary: Value = serde_json::from_slice(&summary_bytes).map_err(|e| invalid("slice", e.to_string()))?;
    if summary["source_model"]["sha256"].as_str() != Some(mesh_sha) {
        return Err(mismatch("slice", "the slice summary binds a different source model"));
    }
    let (gcode_path, gcode_sha) = member_of(&attempt, &summary["gcode"], "gcode")?;
    if let Some(name) = named
        && gcode_path.file_name() != Some(name.as_os_str())
    {
        return Err(invalid("slice", format!("{} is not the attempt's recorded G-code", slice.display())));
    }
    let gcode_bytes = read_capped(&gcode_path, profile.max_gcode_bytes, "slice")?;
    check_sha(&gcode_bytes, &gcode_sha, "slice", &gcode_path)?;
    let (tmf_path, tmf_sha) = member_of(&attempt, &record["raw"]["threemf"], "threemf")?;
    let tmf_bytes = read_capped(&tmf_path, 2 * 1024 * 1024 * 1024, "slice")?;
    check_sha(&tmf_bytes, &tmf_sha, "slice", &tmf_path)?;
    Ok(Slice {
        attempt,
        record_sha,
        gcode: (gcode_path, gcode_bytes, gcode_sha),
        threemf: (tmf_path, tmf_bytes, tmf_sha),
        record,
    })
}

fn export_name_ok(name: &str) -> bool {
    name.strip_prefix('e')
        .is_some_and(|d| d.len() >= 4 && d.bytes().all(|b| b.is_ascii_digit()) && d.parse::<u64>().is_ok_and(|n| n > 0))
}

pub fn run(opts: FeedbackOptions) -> ModelResult<Value> {
    let started = Instant::now();
    if !export_name_ok(&opts.export) {
        return Err(invalid("export", "--export must name an export directory such as e0001"));
    }
    match fs::symlink_metadata(&opts.output) {
        Ok(_) => {
            return Err(fail(
                "feedback_output_exists",
                "output",
                format!("{} already exists; feedback never overwrites an earlier result", opts.output.display()),
                5,
                "Choose a new --output directory.",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(invalid("output", e.to_string())),
    }
    let (profile, policy_artifact) = load_profile(opts.policy.as_deref())?;
    let deadline = started + Duration::from_secs(profile.max_elapsed_s);
    let mut timings: BTreeMap<&str, f64> = BTreeMap::new();
    let mut mark = Instant::now();
    let mut lap = |name: &'static str, timings: &mut BTreeMap<&str, f64>| {
        timings.insert(name, r4(mark.elapsed().as_secs_f64()));
        mark = Instant::now();
    };

    // ------------------------------------------------------------------ export binding
    let document = fs::canonicalize(&opts.document)
        .map_err(|e| invalid("document", format!("{}: {e}", opts.document.display())))?;
    let record_rel = PathBuf::from(format!("exports/{}/record.json", opts.export));
    let record_abs = document.join(&record_rel);
    let record_bytes = read_capped(&record_abs, 64 * 1024 * 1024, "export")?;
    let record_artifact = Artifact {
        path: record_rel.clone(),
        sha256: evidence::digest_bytes(&record_bytes),
    };
    let limits = ReadLimits {
        max_document_bytes: 512 * 1024 * 1024,
        max_admitted_bytes: 16 * 1024 * 1024 * 1024,
        max_elapsed_ms: 120_000,
        cancellation: None,
    };
    let bound = read_export(&document, &record_artifact, &limits, |item: &Artifact, cap: u64| {
        let bytes = fs::read(&item.path).map_err(|e| invalid("export", format!("{}: {e}", item.path.display())))?;
        if bytes.len() as u64 > cap {
            return Err(invalid("export", format!("{} exceeds its read cap", item.path.display())));
        }
        Ok(bytes)
    })?;
    let mesh_path = document.join(&bound.record.mesh.path);
    let mesh_bytes = read_capped(&mesh_path, 2 * 1024 * 1024 * 1024, "export")?;
    let mesh_sha = check_sha(&mesh_bytes, &bound.record.mesh.sha256, "export", &mesh_path)?;
    let format = match bound.record.format.as_str() {
        "stl" => CodecFormat::BinaryStl,
        "3mf" => CodecFormat::Plain3mf,
        other => return Err(invalid("export", format!("unsupported export format {other}"))),
    };
    let reopened = codec::reopen_bytes(&mesh_bytes, format, &CodecLimits::default())?;
    drop(mesh_bytes);
    if reopened.geometry_sha256 != bound.record.geometry_sha256
        || reopened.triangles.len() as u64 != bound.record.triangles
    {
        return Err(mismatch("export", "reopened export geometry differs from its record"));
    }
    let export_tris: Vec<Tri> = reopened.triangles;
    lap("bind_export_s", &mut timings);

    // ------------------------------------------------------------------ slice binding
    let slice = bind_slice(&opts.slice, &mesh_sha, &profile)?;
    let qidi = placement::read_qidi_3mf(&slice.threemf.1)
        .map_err(|e| invalid("slice", format!("cannot read the slice's placement: {e}")))?;
    lap("bind_slice_s", &mut timings);
    let gcode = gcode::read(
        &slice.gcode.1,
        &gcode::GcodeLimits {
            max_lines: profile.max_gcode_lines,
            max_segments: profile.max_segments,
            max_layers: profile.max_layers,
            deadline,
        },
    )
    .map_err(|e| invalid("slice", format!("G-code: {e}")))?;
    lap("read_gcode_s", &mut timings);
    let line_width = gcode
        .config_f64("outer_wall_line_width")
        .or_else(|| gcode.config_f64("line_width"))
        .filter(|w| *w > 0.0)
        .ok_or_else(|| invalid("slice", "the slice G-code does not state outer_wall_line_width or line_width"))?;
    let slice_cfg = |k: &str| gcode.config_f64(k).unwrap_or(0.0);

    // ------------------------------------------------------------------ placement proof
    let to_plate = qidi.transform;
    let to_model = to_plate.inverse().ok_or_else(|| invalid("slice", "the slice placement is singular"))?;
    let plate_tris: Vec<Tri> = export_tris.iter().map(|t| t.map(|p| to_plate.apply(p))).collect();
    let z_mid: Vec<f64> = gcode.layers.iter().map(|l| l.z_mid()).collect();
    let buckets = LayerBuckets::build(&plate_tris, &z_mid, profile.max_index_entries)
        .map_err(|e| fail("feedback_budget_exceeded", "max_index_entries", e, 2, "Raise model_feedback.max_index_entries explicitly."))?;
    let proof = placement::prove(
        &plate_tris,
        &buckets,
        &gcode,
        &placement::ProofPolicy {
            proof_layers: profile.placement_proof_layers,
            samples_per_layer: profile.placement_samples_per_layer,
            search_mm: profile.placement_search_mm,
            max_p95_mm: profile.placement_p95_line_widths * line_width,
            max_median_mm: profile.placement_median_line_widths * line_width,
            max_extent_mm: profile.placement_extent_line_widths * line_width,
            bed_z_tolerance_mm: profile.placement_bed_z_tolerance_mm,
            default_line_width: line_width,
        },
    );
    lap("placement_proof_s", &mut timings);
    let placement_json = json!({
        "source": "slice output 3MF build item and component, less the recorded source offset",
        "plate_from_model": {"rotation": to_plate.r.map(|r| r.map(|v| (v * 1e9).round() / 1e9)), "translation_mm": to_plate.t.map(r4)},
        "z_rotation_deg": r4(to_plate.z_rotation_deg()),
        "determinant": r4(to_plate.det()), "orthonormal_error": to_plate.orthonormal_error(),
        "source_offset_mm": qidi.source_offset.map(r4), "source_offset_declared": qidi.source_offset_declared,
        "slice_face_count": qidi.face_count, "export_triangles": export_tris.len(),
        "slice_source_file": qidi.source_file,
        "proof": proof.report,
    });
    let bindings = json!({
        "export": {"document": document, "record": {"path": record_abs, "sha256": record_artifact.sha256},
            "mesh": {"path": mesh_path, "sha256": mesh_sha, "format": bound.record.format, "triangles": export_tris.len()},
            "feature_map": {"path": document.join(&bound.record.feature_map.path), "sha256": bound.record.feature_map.sha256,
                "source_proof": bound.feature_map_proof},
            "model": bound.record.model},
        "slice": {"attempt": slice.attempt, "record_sha256": slice.record_sha,
            "route": slice.record["route"], "slicer_version": slice.record["slicer_version"],
            "process": slice.record["process"], "input_model_sha256": slice.record["model"]["sha256"],
            "gcode": {"path": slice.gcode.0, "sha256": slice.gcode.2},
            "threemf": {"path": slice.threemf.0, "sha256": slice.threemf.2}},
        "policy": {"path": policy_artifact.path, "sha256": policy_artifact.sha256, "section": "model_feedback"},
    });
    if !proof.pass {
        return Ok(json!({
            "status": "refused",
            "refusal": {"code": "feedback_placement_disagrees", "exit": 1,
                "message": "The slice's own placement does not reproduce the sliced outer walls from the exported mesh; nothing was mapped."},
            "bindings": bindings, "placement": placement_json,
            "slice_gcode": gcode.summary(),
            "resource": {"elapsed_s": r4(started.elapsed().as_secs_f64()), "stages_s": timings, "peak_rss_bytes": peak_rss_bytes()},
        }));
    }

    // ------------------------------------------------------------------ features
    let kinds: BTreeMap<&str, Option<String>> = bound
        .revision
        .features
        .iter()
        .map(|f| (f.id.as_str(), f.kind.clone()))
        .collect();
    for name in &opts.fragile {
        if !bound.feature_map.features.iter().any(|f| &f.name == name) {
            return Err(invalid("fragile", format!("--fragile {name:?} names no feature in the export's feature map")));
        }
    }
    let mut unresolved = Vec::new();
    let mut declared = Vec::new();
    for f in &bound.feature_map.features {
        let kind = kinds.get(f.feature_id.as_str()).cloned().flatten();
        let mut basis = Vec::new();
        if kind.as_deref().is_some_and(|k| k.eq_ignore_ascii_case("fragile")) {
            basis.push("kind:fragile".to_owned());
        }
        if opts.fragile.iter().any(|n| n == &f.name) {
            basis.push("cli:--fragile".to_owned());
        }
        match &f.mapping {
            features_map::ExportMapping::Direct { faces, runs, .. } => declared.push((
                FeatureInfo {
                    id: f.feature_id.clone(),
                    name: f.name.clone(),
                    protect: f.protect,
                    fragile: !basis.is_empty(),
                    fragile_basis: basis,
                    kind,
                    faces: *faces,
                },
                runs.clone(),
            )),
            features_map::ExportMapping::Unresolved { reason, .. } => {
                unresolved.push(json!({"id": f.feature_id, "name": f.name, "reason": reason}));
            }
        }
    }
    let table = FeatureTable::new(export_tris.len(), declared, unresolved)
        .map_err(|e| mismatch("export", format!("feature map: {e}")))?;
    let face_index = FaceIndex::build(&plate_tris, profile.face_index_cell_mm, profile.max_index_entries)
        .map_err(|e| fail("feedback_budget_exceeded", "max_index_entries", e, 2, "Raise model_feedback.max_index_entries or face_index_cell_mm explicitly."))?;
    lap("index_s", &mut timings);

    // ------------------------------------------------------------------ thin walls (FM09)
    let threshold = profile.min_wall_line_widths * line_width;
    let mut priority: Vec<u32> = Vec::new();
    for (i, info) in table.features.iter().enumerate() {
        if info.fragile {
            for f in 0..export_tris.len() as u32 {
                if table.features_of(f).contains(&(i as u16)) {
                    priority.push(f);
                }
            }
        }
    }
    priority.sort_unstable();
    priority.dedup();
    let (sample_faces, sampling) = thin::sample_faces(export_tris.len(), &priority, profile.thin_max_samples);
    let remaining_ms = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
    let thin_policy = thin::ThinPolicy {
        threshold_mm: threshold,
        probe_mm: profile.thin_probe_line_widths * line_width,
        agreement_tolerance_mm: profile.thin_agreement_tolerance_mm,
        max_samples: profile.thin_max_samples,
        max_component_queries: profile.thin_max_component_queries,
        max_elapsed_ms: (profile.thin_max_elapsed_s * 1000).min(remaining_ms.max(1)),
        artefact: crate::modeller::measure::artefact::ArtefactRule {
            max_mm: profile.thin_artefact_max_mm,
            sheet_max_angle_deg: profile.thin_artefact_sheet_max_angle_deg,
        },
    };
    let (thin_samples, thin_report, thin_complete) =
        match thin::screen(&export_tris, &sample_faces, sampling, &thin_policy) {
            Ok(s) => (s.below, s.report, true),
            Err(e) => (
                Vec::new(),
                json!({"status": "not_completed", "error": {"code": e.code, "message": e.message}}),
                false,
            ),
        };
    lap("thin_screen_s", &mut timings);

    // ------------------------------------------------------------------ analysis
    let policy = analyse::Policy {
        line_width,
        cell_mm: profile.raster_cell_mm,
        max_raster_cells: profile.max_raster_cells,
        island_xy_tolerance_mm: profile.island_xy_tolerance_line_widths * line_width,
        island_min_area_mm2: profile.island_min_area_mm2,
        support_top_gap_mm: slice_cfg("support_top_z_distance"),
        support_bottom_gap_mm: slice_cfg("support_bottom_z_distance"),
        support_xy_gap_mm: slice_cfg("support_object_xy_distance"),
        contact_xy_tolerance_mm: profile.contact_xy_tolerance_mm,
        contact_z_tolerance_mm: profile.contact_z_tolerance_mm,
        contact_min_area_mm2: profile.contact_min_area_mm2,
        contact_link_layers: profile.contact_link_layers,
        overhang_min_deg: profile.overhang_min_from_vertical_deg,
        overhang_min_patch_area_mm2: profile.overhang_min_patch_area_mm2,
        overhang_bed_exclusion_mm: profile.overhang_bed_exclusion_mm,
        thin_threshold_mm: threshold,
        thin_cluster_link_mm: profile.thin_cluster_link_mm,
        thin_window_mm: profile.thin_window_line_widths * line_width,
        thin_absent_coverage: profile.thin_gcode_absent_coverage,
        thin_partial_coverage: profile.thin_gcode_partial_coverage,
        thin_gcode_max_abs_normal_z: profile.thin_gcode_max_abs_normal_z,
        thin_width_scan_mm: profile.thin_width_scan_line_widths * line_width,
        thin_width_step_mm: profile.thin_width_step_mm,
        face_search_radius_mm: profile.face_search_radius_mm,
        mapping_points: profile.mapping_points_per_finding,
        max_findings_per_kind: profile.max_findings_per_kind,
    };
    let ctx = analyse::Context {
        gcode: &gcode,
        tris: &plate_tris,
        buckets: &buckets,
        faces: &face_index,
        table: &table,
        to_model,
        to_plate,
        policy: &policy,
        deadline,
    };
    let outcome = analyse::analyse(&ctx, &thin_samples);
    lap("analyse_s", &mut timings);

    // ------------------------------------------------------------------ report
    let mut findings = outcome.findings;
    findings.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then(b.severity.total_cmp(&a.severity))
            .then(a.layer.cmp(&b.layer))
            .then(a.point[0].total_cmp(&b.point[0]))
            .then(a.point[1].total_cmp(&b.point[1]))
    });
    let summary = feature_summary(&table, &findings, &outcome.thin_artefacts);
    let artefact_rule = thin_policy.artefact.describe();
    let artefacts_json: Vec<Value> = outcome.thin_artefacts.iter().map(|a| a.to_json(&to_model)).collect();
    let artefact_samples: usize = outcome.thin_artefacts.iter().map(|a| a.samples).sum();
    let thin_artefacts = json!({"groups": artefacts_json.len(), "samples": artefact_samples,
        "rule": artefact_rule, "gcode_corroboration": "a witnessed hit stays a thin_wall finding only when its G-code width is a thin bead (a narrow deposited run below the thin-wall threshold)",
        "items": artefacts_json});
    let mut counts = BTreeMap::new();
    let mut listed: Vec<Value> = Vec::new();
    for kind in Kind::ALL {
        let of: Vec<&Finding> = findings.iter().filter(|f| f.kind == kind).collect();
        let fragile = of.iter().filter(|f| f.mapping.fragile()).count();
        counts.insert(kind.name(), json!({"found": of.len(), "listed": of.len().min(profile.max_findings_per_kind), "fragile": fragile}));
        listed.extend(of.iter().take(profile.max_findings_per_kind).map(|f| f.to_json(&to_model)));
    }
    let layers_read = gcode.layers.len();
    let examined_last = outcome
        .examined_layers
        .checked_sub(1)
        .map(|i| json!({"layer": gcode.layers[i].index, "z_top_mm": r4(gcode.layers[i].z_top)}));
    let complete = gcode.complete && outcome.layer_pass_complete && thin_complete;
    let mut incomplete = Vec::new();
    if let Some(r) = &gcode.stop_reason {
        incomplete.push(format!("G-code reading stopped: {r}"));
    }
    if let Some(r) = &outcome.stop_reason {
        incomplete.push(format!("layer analysis stopped: {r}"));
    }
    if !thin_complete {
        incomplete.push("FM09 thin-wall screening did not complete".to_owned());
    }
    let coverage = json!({
        "complete": complete,
        "layers_in_slice": gcode.layers_total, "layers_read": layers_read,
        "layers_examined": outcome.examined_layers, "last_examined": examined_last,
        "incomplete_reasons": incomplete,
        "rule": "Only examined layers can contribute islands and support contacts; an unexamined layer is never reported clean.",
    });
    let parameters = json!({
        "line_width_mm": line_width, "line_width_source": "slice G-code outer_wall_line_width",
        "thin_wall_threshold_mm": r4(threshold),
        "overhang_min_from_vertical_deg": profile.overhang_min_from_vertical_deg,
        "island_xy_tolerance_mm": r4(policy.island_xy_tolerance_mm),
        "support_gaps_from_slice_mm": {"top_z": policy.support_top_gap_mm, "bottom_z": policy.support_bottom_gap_mm, "xy": policy.support_xy_gap_mm},
        "contact_tolerance_mm": {"xy": profile.contact_xy_tolerance_mm, "z": profile.contact_z_tolerance_mm},
        "face_search_radius_mm": profile.face_search_radius_mm,
        "raster": outcome.raster,
        "slice_config": gcode.config,
    });
    let does_not_establish = [
        "physical breakage, support-removal damage or surface scarring (slicer-predicted contact only)",
        "printability: a finding list is screening evidence, not acceptance",
        "mapping accuracy beyond the proven placement residual and the declared tolerances",
        "a certified global thickness minimum (FM09 samples are bounded)",
    ];
    let document_json = json!({
        "schema": SCHEMA,
        "bindings": bindings,
        "placement": placement_json,
        "coverage": coverage,
        "parameters": parameters,
        "features": table.describe(),
        "feature_summary": summary,
        "counts": counts,
        "findings": listed,
        "thin_screen": thin_report,
        "thin_gcode_check": outcome.thin_gcode,
        "thin_artefacts": thin_artefacts,
        "overhang_below_min_area": outcome.overhang_suppressed,
        "slice_gcode": gcode.summary(),
        "notes": outcome.notes,
        "does_not_establish": does_not_establish,
    });
    let bytes = serde_json::to_vec_pretty(&document_json).expect("feedback JSON");
    fs::create_dir(&opts.output).map_err(|e| {
        let exit = if e.kind() == std::io::ErrorKind::AlreadyExists { 5 } else { 2 };
        fail("feedback_output", "output", format!("{}: {e}", opts.output.display()), exit, "Choose a new --output directory whose parent exists.")
    })?;
    let out_path = opts.output.join("feedback.json");
    fs::write(&out_path, &bytes).map_err(|e| invalid("output", format!("{}: {e}", out_path.display())))?;
    lap("write_s", &mut timings);
    let reply: Vec<Value> = listed
        .iter()
        .filter(|f| f["fragile"] == true)
        .chain(listed.iter().filter(|f| f["fragile"] != true))
        .take(profile.reply_findings)
        .cloned()
        .collect();
    Ok(json!({
        "status": if complete { "mapped" } else { "incomplete" },
        "complete": complete,
        "feedback": {"path": out_path, "sha256": evidence::digest_bytes(&bytes)},
        "bindings": document_json["bindings"],
        "placement": {"z_rotation_deg": document_json["placement"]["z_rotation_deg"],
            "translation_mm": document_json["placement"]["plate_from_model"]["translation_mm"],
            "proof": {"pass": true, "residual_mm": document_json["placement"]["proof"]["residual_mm"],
                "samples": document_json["placement"]["proof"]["samples"], "proof_layers": document_json["placement"]["proof"]["proof_layers"]}},
        "coverage": document_json["coverage"],
        "counts": document_json["counts"],
        "thin_artefacts": {"groups": document_json["thin_artefacts"]["groups"], "samples": document_json["thin_artefacts"]["samples"],
            "first": document_json["thin_artefacts"]["items"].as_array().map(|a| a.iter().take(8).cloned().collect::<Vec<_>>())},
        "feature_summary": document_json["feature_summary"],
        "findings": reply,
        "does_not_establish": does_not_establish,
        "resource": {"elapsed_s": r4(started.elapsed().as_secs_f64()), "stages_s": timings, "peak_rss_bytes": peak_rss_bytes(),
            "budget": {"max_elapsed_s": profile.max_elapsed_s, "max_gcode_lines": profile.max_gcode_lines,
                "max_segments": profile.max_segments, "max_layers": profile.max_layers, "thin_max_samples": profile.thin_max_samples}},
    }))
}

use super::adapters::export::feature_map as features_map;

fn feature_summary(table: &FeatureTable, findings: &[Finding], artefacts: &[analyse::ArtefactGroup]) -> Value {
    #[derive(Default)]
    struct Row {
        count: BTreeMap<&'static str, usize>,
        worst: BTreeMap<&'static str, f64>,
        fragile_contacts: usize,
        artefact_groups: usize,
    }
    let mut rows: BTreeMap<Option<usize>, Row> = BTreeMap::new();
    let index: BTreeMap<&str, usize> = table.features.iter().enumerate().map(|(i, f)| (f.id.as_str(), i)).collect();
    for a in artefacts {
        let mut targets: Vec<Option<usize>> = a.mapping.features.iter().filter(|s| s.share > 0.0).map(|s| index.get(s.id.as_str()).copied()).collect();
        if a.mapping.unnamed_share > 0.0 || targets.is_empty() {
            targets.push(None);
        }
        for t in targets {
            rows.entry(t).or_default().artefact_groups += 1;
        }
    }
    for f in findings {
        let mut targets: Vec<Option<usize>> = f.mapping.features.iter().filter(|s| s.share > 0.0).map(|s| index.get(s.id.as_str()).copied()).collect();
        if f.mapping.unnamed_share > 0.0 || targets.is_empty() {
            targets.push(None);
        }
        for t in targets {
            let row = rows.entry(t).or_default();
            let name = f.kind.name();
            *row.count.entry(name).or_default() += 1;
            // Thin walls: smallest thickness is worst; other kinds: largest area.
            let better = |old: f64| if f.kind == Kind::ThinWall { f.worst_value < old } else { f.worst_value > old };
            let slot = row.worst.entry(name).or_insert(f.worst_value);
            if better(*slot) {
                *slot = f.worst_value;
            }
            if f.kind == Kind::SupportContact && t.is_some_and(|i| table.features[i].fragile) {
                row.fragile_contacts += 1;
            }
        }
    }
    let describe = |row: Option<&Row>| {
        let row_counts: BTreeMap<&str, usize> = Kind::ALL.iter().map(|k| (k.name(), row.and_then(|r| r.count.get(k.name()).copied()).unwrap_or(0))).collect();
        let worst = json!({
            "thin_wall_min_thickness_mm": row.and_then(|r| r.worst.get("thin_wall")).map(|v| r4(*v)),
            "floating_island_max_area_mm2": row.and_then(|r| r.worst.get("floating_island")).map(|v| r4(*v)),
            "overhang_max_patch_area_mm2": row.and_then(|r| r.worst.get("overhang")).map(|v| r4(*v)),
            "support_contact_max_area_mm2": row.and_then(|r| r.worst.get("support_contact")).map(|v| r4(*v)),
        });
        (row_counts, worst, row.map_or(0, |r| r.fragile_contacts), row.map_or(0, |r| r.artefact_groups))
    };
    let mut out = Vec::new();
    for (i, info) in table.features.iter().enumerate() {
        let (counts, worst, fragile_contacts, artefact_groups) = describe(rows.get(&Some(i)));
        out.push(json!({"id": info.id, "name": info.name, "fragile": info.fragile, "protect": info.protect,
            "counts": counts, "worst": worst, "fragile_support_contacts": fragile_contacts, "thin_artefact_groups": artefact_groups}));
    }
    let (counts, worst, _, artefact_groups) = describe(rows.get(&None));
    out.push(json!({"id": null, "name": "(no named feature)", "fragile": false, "protect": false,
        "counts": counts, "worst": worst, "fragile_support_contacts": 0, "thin_artefact_groups": artefact_groups}));
    Value::Array(out)
}

pub fn contract() -> Value {
    json!({
        "command": "model feedback",
        "schema": SCHEMA,
        "arguments": ["--document DOC", "--export eNNNN", "--slice ATTEMPT_DIR|ATTEMPT_GCODE", "--fragile NAME (repeatable)", "--output NEW_DIR", "--policy TOML (optional; default profiles/thresholds-default.toml [model_feedback])"],
        "binding": "Export record, mesh and feature map through the checked-export reader; the QIDI attempt's slice-record input sha256 must equal the export mesh sha256, and its summary, G-code and 3MF hashes must match (exit 5 otherwise).",
        "placement": "Read from the slice output 3MF build item/component and source offset, then proven against outer-wall beads per layer; disagreement beyond the declared residual refuses with exit 1 and maps nothing.",
        "kinds": ["thin_wall", "floating_island", "overhang", "support_contact"],
        "finding_fields": ["kind", "layer", "z_mm", "plate{point_mm,bbox_xy_mm}", "model{point_mm}", "measured", "features[{id,name,share,fragile,protect}]", "unnamed_share", "unmapped_share", "fragile", "evidence"],
        "fragile": "A feature declared with kind \"fragile\", or named with --fragile.",
        "thin_wall_width": "measured.deposited_width_mm: contiguous model-bead run (bead widths from extrusion) along each probe's inward normal; none | thin_bead | wide",
        "thin_artefacts": "Probes below thin_artefact_max_mm with a coincident_sheet, self_contact or fold witness are not thin walls unless their deposited width is a thin_bead; they are listed under thin_artefacts with location, features and witness.",
        "incomplete": "A budget stop exits 1 (feedback_incomplete) with the examined layer range; unexamined layers are never clean.",
        "output": "NEW_DIR/feedback.json (deterministic); never overwritten.",
        "does_not_establish": ["physical breakage or support-removal damage", "printability", "mapping beyond the proven placement and declared tolerances"],
    })
}
