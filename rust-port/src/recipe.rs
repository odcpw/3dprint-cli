//! Explicit print intent validation and hash-bound, relative asset resolution.

use crate::evidence::{Artifact, artifact, verify};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const SCHEMA: &str = "3dp/recipe/1";
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct RecipeFailure {
    pub code: &'static str,
    pub message: String,
    pub field: Option<String>,
    pub exit_code: i32,
}

impl RecipeFailure {
    fn field(path: &str, message: impl AsRef<str>) -> Self {
        Self {
            code: "invalid_recipe",
            message: format!("{path}: {}", message.as_ref()),
            field: Some(path.to_owned()),
            exit_code: 2,
        }
    }

    fn document(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            field: None,
            exit_code: 2,
        }
    }
}

fn object<'a>(
    value: &'a Value,
    path: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>, RecipeFailure> {
    let map = value
        .as_object()
        .ok_or_else(|| RecipeFailure::field(path, "Expected an object"))?;
    let mut missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|key| !map.contains_key(*key))
        .collect();
    missing.sort();
    if let Some(key) = missing.first() {
        return Err(RecipeFailure::field(
            &format!("{path}.{key}"),
            "Required intent is missing",
        ));
    }
    let mut unknown: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|key| !required.contains(key) && !optional.contains(key))
        .collect();
    unknown.sort();
    if let Some(key) = unknown.first() {
        return Err(RecipeFailure::field(
            &format!("{path}.{key}"),
            "Unknown field",
        ));
    }
    Ok(map)
}

fn sequence<'a>(
    value: &'a Value,
    path: &str,
    minimum: usize,
    maximum: usize,
) -> Result<&'a Vec<Value>, RecipeFailure> {
    value
        .as_array()
        .filter(|array| (minimum..=maximum).contains(&array.len()))
        .ok_or_else(|| RecipeFailure::field(path, format!("Expected {minimum}..{maximum} entries")))
}

fn number(
    value: &Value,
    path: &str,
    minimum: f64,
    maximum: Option<f64>,
    strict: bool,
    integer: bool,
) -> Result<f64, RecipeFailure> {
    let numeric = if integer {
        value.as_i64().map(|n| n as f64)
    } else {
        value.as_f64()
    };
    let numeric = numeric.filter(|n| n.is_finite()).ok_or_else(|| {
        RecipeFailure::field(
            path,
            if integer {
                "Expected a finite integer"
            } else {
                "Expected a finite number"
            },
        )
    })?;
    if numeric < minimum
        || (strict && numeric == minimum)
        || maximum.is_some_and(|limit| numeric > limit)
    {
        return Err(RecipeFailure::field(
            path,
            "Value is outside the permitted range",
        ));
    }
    Ok(numeric)
}

fn choice<'a>(value: &'a Value, path: &str, values: &[&str]) -> Result<&'a str, RecipeFailure> {
    value
        .as_str()
        .filter(|value| values.contains(value))
        .ok_or_else(|| RecipeFailure::field(path, format!("Expected one of {}", values.join(", "))))
}

fn name(value: &Value, path: &str) -> Result<String, RecipeFailure> {
    let valid = Regex::new(r"^[a-z][a-z0-9_-]{0,63}$").unwrap();
    value
        .as_str()
        .filter(|value| valid.is_match(value))
        .map(str::to_owned)
        .ok_or_else(|| {
            RecipeFailure::field(
                path,
                "Use a lowercase name with letters, digits, underscores or hyphens",
            )
        })
}

fn text(value: &Value, path: &str, maximum: usize) -> Result<(), RecipeFailure> {
    if value
        .as_str()
        .is_some_and(|value| (1..=maximum).contains(&value.chars().count()))
    {
        Ok(())
    } else {
        Err(RecipeFailure::field(
            path,
            format!("Expected 1..{maximum} characters"),
        ))
    }
}

fn vector(value: &Value, path: &str) -> Result<[f64; 3], RecipeFailure> {
    let array = sequence(value, path, 3, 3)?;
    Ok([
        number(
            &array[0],
            &format!("{path}[0]"),
            -1e6,
            Some(1e6),
            false,
            false,
        )?,
        number(
            &array[1],
            &format!("{path}[1]"),
            -1e6,
            Some(1e6),
            false,
            false,
        )?,
        number(
            &array[2],
            &format!("{path}[2]"),
            -1e6,
            Some(1e6),
            false,
            false,
        )?,
    ])
}

fn checked_asset(value: &mut Value, path: &str, base: &Path) -> Result<(), RecipeFailure> {
    object(value, path, &["path", "sha256"], &[])?;
    let source = value["path"]
        .as_str()
        .ok_or_else(|| RecipeFailure::field(path, "Expected path and SHA-256"))?;
    let sha = value["sha256"]
        .as_str()
        .ok_or_else(|| RecipeFailure::field(path, "Expected path and SHA-256"))?;
    let hash = Regex::new(r"^[0-9a-f]{64}$").unwrap();
    if !hash.is_match(sha) {
        return Err(RecipeFailure::field(path, "Expected path and SHA-256"));
    }
    let source = PathBuf::from(source);
    let resolved = if source.is_absolute() {
        source
    } else {
        base.join(source)
    };
    let resolved = crate::native_slice::resolver::identity(&resolved)
        .map_err(|error| RecipeFailure::field(path, error.to_string()))?;
    let item = Artifact {
        path: resolved,
        sha256: sha.to_owned(),
    };
    verify(&item).map_err(|_| {
        RecipeFailure::field(
            path,
            format!("Artifact changed or disappeared: {}", item.path.display()),
        )
    })?;
    *value = json!(item);
    Ok(())
}

pub fn load(path: &Path) -> Result<(Value, Artifact), RecipeFailure> {
    let path = path
        .canonicalize()
        .map_err(|error| RecipeFailure::document("missing_file", error.to_string()))?;
    let size = path
        .metadata()
        .map_err(|error| RecipeFailure::document("missing_file", error.to_string()))?
        .len();
    if size > MAX_MANIFEST_BYTES {
        return Err(RecipeFailure::document(
            "manifest_limit",
            format!("Manifest exceeds 8 MiB: {}", path.display()),
        ));
    }
    let binding = artifact(&path)
        .map_err(|error| RecipeFailure::document("missing_artifact", error.to_string()))?;
    let content = fs::read(&path)
        .map_err(|error| RecipeFailure::document("unreadable_file", error.to_string()))?;
    let data: Value = serde_json::from_slice(&content).map_err(|error| {
        RecipeFailure::document(
            "manifest_json",
            format!("Invalid manifest {}: {error}", path.display()),
        )
    })?;
    if !data.is_object() {
        return Err(RecipeFailure::document(
            "manifest_schema",
            format!("Expected an object in {}", path.display()),
        ));
    }
    verify(&binding).map_err(|_| {
        RecipeFailure::document(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", path.display()),
        )
    })?;
    let base = path.parent().unwrap();
    Ok((validate(&data, base)?, binding))
}

pub fn validate(value: &Value, base: &Path) -> Result<Value, RecipeFailure> {
    let mut data = value.clone();
    object(
        &data,
        "$",
        &[
            "schema",
            "name",
            "references",
            "size",
            "construction",
            "materials",
            "regions",
            "protected_features",
            "bed",
            "repair",
            "text",
            "process",
            "filaments",
            "output",
            "budgets",
        ],
        &[],
    )?;
    if data["schema"] != SCHEMA {
        return Err(RecipeFailure::field(
            "$.schema",
            format!("Expected {SCHEMA}; legacy jobs need explicit recipe intent"),
        ));
    }
    name(&data["name"], "$.name")?;
    let references = sequence(&data["references"], "$.references", 1, 6)?;
    let mut seen = HashSet::new();
    for (index, reference) in references.iter().enumerate() {
        let path = format!("$.references[{index}]");
        object(reference, &path, &["name", "direction", "image"], &[])?;
        let reference_name = name(&reference["name"], &format!("{path}.name"))?;
        if !seen.insert(reference_name) {
            return Err(RecipeFailure::field(
                &format!("{path}.name"),
                "Duplicate reference name",
            ));
        }
        choice(
            &reference["direction"],
            &format!("{path}.direction"),
            &["+X", "-X", "+Y", "-Y", "+Z", "-Z"],
        )?;
    }
    for (index, reference) in data["references"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        checked_asset(
            &mut reference["image"],
            &format!("$.references[{index}].image"),
            base,
        )?;
    }
    object(
        &data["size"],
        "$.size",
        &["height_mm", "tolerance_mm"],
        &["bounds_mm"],
    )?;
    let height = number(
        &data["size"]["height_mm"],
        "$.size.height_mm",
        0.0,
        Some(10000.0),
        true,
        false,
    )?;
    let tolerance = number(
        &data["size"]["tolerance_mm"],
        "$.size.tolerance_mm",
        0.0,
        Some(height),
        false,
        false,
    )?;
    if let Some(bounds) = data["size"].get("bounds_mm") {
        let bounds = sequence(bounds, "$.size.bounds_mm", 2, 2)?;
        let low = vector(&bounds[0], "$.size.bounds_mm[0]")?;
        let high = vector(&bounds[1], "$.size.bounds_mm[1]")?;
        if (0..3).any(|axis| low[axis] >= high[axis]) {
            return Err(RecipeFailure::field(
                "$.size.bounds_mm",
                "Minimum must be below maximum on every axis",
            ));
        }
        if (high[2] - low[2] - height).abs() > tolerance {
            return Err(RecipeFailure::field(
                "$.size.bounds_mm",
                "Expected bounding height disagrees with requested height and tolerance",
            ));
        }
    }
    object(
        &data["construction"],
        "$.construction",
        &["kind", "components", "cavities", "openings"],
        &["retained_components"],
    )?;
    let construction = &data["construction"];
    let kind = choice(
        &construction["kind"],
        "$.construction.kind",
        &["solid", "hollow", "openwork", "multipart"],
    )?;
    let components = choice(
        &construction["components"],
        "$.construction.components",
        &["preserve", "largest"],
    )?;
    let cavities = choice(
        &construction["cavities"],
        "$.construction.cavities",
        &["preserve", "fill"],
    )?;
    choice(
        &construction["openings"],
        "$.construction.openings",
        &["preserve", "may_close"],
    )?;
    let default_retained = json!([]);
    let retained = sequence(
        construction
            .get("retained_components")
            .unwrap_or(&default_retained),
        "$.construction.retained_components",
        0,
        64,
    )?;
    let mut retained_names = HashSet::new();
    for (index, item) in retained.iter().enumerate() {
        let name = name(
            item,
            &format!("$.construction.retained_components[{index}]"),
        )?;
        if !retained_names.insert(name) {
            return Err(RecipeFailure::field(
                "$.construction.retained_components",
                "Duplicate component names",
            ));
        }
    }
    if retained.len() > 1 && components == "largest" {
        return Err(RecipeFailure::field(
            "$.construction.components",
            "Largest-only policy conflicts with multiple retained components",
        ));
    }
    if kind == "hollow" && cavities == "fill" {
        return Err(RecipeFailure::field(
            "$.construction.cavities",
            "A hollow construction cannot fill its intended cavity",
        ));
    }
    validate_remaining(&mut data, base, height)?;
    Ok(data)
}

fn validate_remaining(data: &mut Value, base: &Path, height: f64) -> Result<(), RecipeFailure> {
    let mut material_names = HashSet::new();
    let colour = Regex::new(r"^#[0-9A-Fa-f]{6}$").unwrap();
    for (index, material) in sequence(&data["materials"], "$.materials", 1, 32)?
        .iter()
        .enumerate()
    {
        let path = format!("$.materials[{index}]");
        object(material, &path, &["name", "display_rgb"], &[])?;
        let material_name = name(&material["name"], &format!("{path}.name"))?;
        if !material_names.insert(material_name) {
            return Err(RecipeFailure::field(
                &format!("{path}.name"),
                "Duplicate material name",
            ));
        }
        if !material["display_rgb"]
            .as_str()
            .is_some_and(|value| colour.is_match(value))
        {
            return Err(RecipeFailure::field(
                &format!("{path}.display_rgb"),
                "Expected #RRGGBB display colour",
            ));
        }
    }
    let mut sorted_materials: Vec<&str> = material_names.iter().map(String::as_str).collect();
    sorted_materials.sort();
    let mut region_names = HashSet::new();
    for (index, region) in sequence(&data["regions"], "$.regions", 0, 128)?
        .iter()
        .enumerate()
    {
        let path = format!("$.regions[{index}]");
        object(
            region,
            &path,
            &["name", "material", "intent"],
            &["selection"],
        )?;
        let region_name = name(&region["name"], &format!("{path}.name"))?;
        if !region_names.insert(region_name) {
            return Err(RecipeFailure::field(
                &format!("{path}.name"),
                "Duplicate region name",
            ));
        }
        choice(
            &region["material"],
            &format!("{path}.material"),
            &sorted_materials,
        )?;
        text(&region["intent"], &format!("{path}.intent"), 2000)?;
    }
    for (index, region) in data["regions"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        if region.get("selection").is_some() {
            checked_asset(
                &mut region["selection"],
                &format!("$.regions[{index}].selection"),
                base,
            )?;
        }
    }
    let mut feature_names = HashSet::new();
    for (index, feature) in sequence(&data["protected_features"], "$.protected_features", 0, 128)?
        .iter()
        .enumerate()
    {
        let path = format!("$.protected_features[{index}]");
        object(feature, &path, &["name", "kind", "intent"], &["selection"])?;
        let feature_name = name(&feature["name"], &format!("{path}.name"))?;
        if !feature_names.insert(feature_name) {
            return Err(RecipeFailure::field(
                &format!("{path}.name"),
                "Duplicate protected feature name",
            ));
        }
        choice(
            &feature["kind"],
            &format!("{path}.kind"),
            &["geometry", "colour", "text", "opening"],
        )?;
        text(&feature["intent"], &format!("{path}.intent"), 2000)?;
    }
    for (index, feature) in data["protected_features"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        if feature.get("selection").is_some() {
            checked_asset(
                &mut feature["selection"],
                &format!("$.protected_features[{index}].selection"),
                base,
            )?;
        }
    }
    object(&data["bed"], "$.bed", &["floor_cut_mm"], &[])?;
    let floor_cut = number(
        &data["bed"]["floor_cut_mm"],
        "$.bed.floor_cut_mm",
        0.0,
        Some(height),
        false,
        false,
    )?;
    if floor_cut >= height {
        return Err(RecipeFailure::field(
            "$.bed.floor_cut_mm",
            "Cut must be below target height",
        ));
    }
    object(
        &data["repair"],
        "$.repair",
        &[
            "dilation_mm",
            "smooth_mm",
            "pitch_mm",
            "closing_steps",
            "remesh_mm",
            "rescale_input",
        ],
        &[],
    )?;
    for key in ["dilation_mm", "smooth_mm"] {
        number(
            &data["repair"][key],
            &format!("$.repair.{key}"),
            0.0,
            Some(height),
            false,
            false,
        )?;
    }
    number(
        &data["repair"]["pitch_mm"],
        "$.repair.pitch_mm",
        0.0,
        Some(height),
        true,
        false,
    )?;
    number(
        &data["repair"]["closing_steps"],
        "$.repair.closing_steps",
        0.0,
        Some(16.0),
        false,
        true,
    )?;
    if !data["repair"]["rescale_input"].is_boolean() {
        return Err(RecipeFailure::field(
            "$.repair.rescale_input",
            "Expected Boolean",
        ));
    }
    if !data["repair"]["remesh_mm"].is_null() {
        number(
            &data["repair"]["remesh_mm"],
            "$.repair.remesh_mm",
            0.0,
            Some(height),
            true,
            false,
        )?;
        if data["construction"]["cavities"] != "fill" {
            return Err(RecipeFailure::field(
                "$.repair.remesh_mm",
                "Voxel reconstruction requires explicit cavity-fill intent",
            ));
        }
    }
    let mut text_names = HashSet::new();
    let mut sorted_regions: Vec<&str> = region_names.iter().map(String::as_str).collect();
    sorted_regions.sort();
    for (index, item) in sequence(&data["text"], "$.text", 0, 16)?.iter().enumerate() {
        let path = format!("$.text[{index}]");
        object(
            item,
            &path,
            &["name", "content", "font", "material", "placement"],
            &[],
        )?;
        let text_name = name(&item["name"], &format!("{path}.name"))?;
        if !text_names.insert(text_name) {
            return Err(RecipeFailure::field(
                &format!("{path}.name"),
                "Duplicate text name",
            ));
        }
        text(&item["content"], &format!("{path}.content"), 256)?;
        choice(
            &item["material"],
            &format!("{path}.material"),
            &sorted_materials,
        )?;
        object(
            &item["placement"],
            &format!("{path}.placement"),
            &["region", "height_mm", "relief_mm", "offset_mm"],
            &[],
        )?;
        choice(
            &item["placement"]["region"],
            &format!("{path}.placement.region"),
            &sorted_regions,
        )?;
        for key in ["height_mm", "relief_mm"] {
            number(
                &item["placement"][key],
                &format!("{path}.placement.{key}"),
                0.0,
                Some(height),
                true,
                false,
            )?;
        }
        vector(
            &item["placement"]["offset_mm"],
            &format!("{path}.placement.offset_mm"),
        )?;
    }
    for (index, item) in data["text"].as_array_mut().unwrap().iter_mut().enumerate() {
        checked_asset(&mut item["font"], &format!("$.text[{index}].font"), base)?;
    }
    object(
        &data["process"],
        "$.process",
        &["nozzle_mm", "printer_profile", "process_profile"],
        &[],
    )?;
    number(
        &data["process"]["nozzle_mm"],
        "$.process.nozzle_mm",
        0.0,
        Some(5.0),
        true,
        false,
    )?;
    for key in ["printer_profile", "process_profile"] {
        checked_asset(&mut data["process"][key], &format!("$.process.{key}"), base)?;
    }
    let filaments = data["filaments"]
        .as_object()
        .filter(|map| (1..=32).contains(&map.len()))
        .ok_or_else(|| {
            RecipeFailure::field("$.filaments", "Expected 1..32 named profile artifacts")
        })?;
    for key in filaments.keys() {
        name(&json!(key), &format!("$.filaments.{key}"))?;
    }
    let keys: Vec<String> = filaments.keys().cloned().collect();
    for key in &keys {
        checked_asset(
            &mut data["filaments"][key],
            &format!("$.filaments.{key}"),
            base,
        )?;
    }
    object(
        &data["output"],
        "$.output",
        &["mode"],
        &["filament", "material_to_filament"],
    )?;
    let mode = choice(
        &data["output"]["mode"],
        "$.output.mode",
        &["white", "mapped"],
    )?;
    if mode == "white" {
        if data["output"].get("material_to_filament").is_some()
            || data["output"]["filament"] != "white"
        {
            return Err(RecipeFailure::field(
                "$.output",
                "White output requires filament white and no material map",
            ));
        }
        if data["filaments"].get("white").is_none() {
            return Err(RecipeFailure::field(
                "$.filaments.white",
                "White output needs its profile",
            ));
        }
    } else {
        let mapping = data["output"]
            .get("material_to_filament")
            .and_then(Value::as_object);
        let mapped_names: HashSet<String> = mapping
            .map(|map| map.keys().cloned().collect())
            .unwrap_or_default();
        if data["output"].get("filament").is_some()
            || mapping.is_none()
            || mapped_names != material_names
        {
            return Err(RecipeFailure::field(
                "$.output.material_to_filament",
                "Map every design material exactly once",
            ));
        }
        let sorted_filaments: Vec<&str> = keys.iter().map(String::as_str).collect();
        for (key, value) in mapping.unwrap() {
            choice(
                value,
                &format!("$.output.material_to_filament.{key}"),
                &sorted_filaments,
            )?;
        }
    }
    object(
        &data["budgets"],
        "$.budgets",
        &[
            "max_iterations",
            "max_generations",
            "timeout_s",
            "memory_gib",
            "disk_gib",
        ],
        &[],
    )?;
    for (key, minimum, maximum, integer) in [
        ("max_iterations", 1.0, 100.0, true),
        ("max_generations", 0.0, 8.0, true),
        ("timeout_s", 1.0, 3600.0, true),
        ("memory_gib", 1.0, 48.0, false),
        ("disk_gib", 1.0, 1024.0, false),
    ] {
        number(
            &data["budgets"][key],
            &format!("$.budgets.{key}"),
            minimum,
            Some(maximum),
            false,
            integer,
        )?;
    }
    Ok(())
}

pub fn repair_arguments(recipe: &Value) -> crate::geometry::RepairPolicy {
    let policy = &recipe["repair"];
    crate::geometry::RepairPolicy {
        dilation_mm: policy["dilation_mm"].as_f64().unwrap(),
        smooth_mm: policy["smooth_mm"].as_f64().unwrap(),
        pitch_mm: policy["pitch_mm"].as_f64().unwrap(),
        remesh_mm: policy["remesh_mm"].as_f64(),
        closing_steps: policy["closing_steps"].as_i64().unwrap() as i32,
        rescale_input: policy["rescale_input"].as_bool().unwrap(),
        fill_enclosed: recipe["construction"]["cavities"] == "fill",
        components: recipe["construction"]["components"]
            .as_str()
            .unwrap()
            .to_owned(),
        floor_mm: recipe["bed"]["floor_cut_mm"].as_f64().unwrap(),
        interior: "surface".to_owned(),
        offset_mm: 0.0,
        fit_height: false,
    }
}

pub fn reference_images(recipe: &Value) -> Result<Map<String, Value>, RecipeFailure> {
    let mut images = Map::new();
    for reference in recipe["references"].as_array().unwrap() {
        let view = match reference["direction"].as_str().unwrap() {
            "-Y" => "front",
            "+Y" => "back",
            "+X" => "left",
            "-X" => "right",
            _ => {
                return Err(RecipeFailure::document(
                    "generation_view",
                    "Reference adapter currently supports four side views.",
                ));
            }
        };
        if images.contains_key(view) {
            return Err(RecipeFailure::document(
                "generation_view",
                "Duplicate reference direction.",
            ));
        }
        images.insert(view.to_owned(), reference["image"].clone());
    }
    if !images.contains_key("front") {
        return Err(RecipeFailure::document(
            "generation_view",
            "Recipe needs a front (-Y) reference.",
        ));
    }
    Ok(images)
}
