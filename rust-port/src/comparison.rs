//! Native bounded image diagnostics for matched render views.

use crate::evidence::{Artifact, artifact, verify, write_json};
use image::{GenericImageView, Rgba, RgbaImage};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io::BufReader;
use std::path::Path;

#[derive(Debug)]
pub struct CompareFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
fn fail(code: &'static str, message: impl Into<String>, exit_code: i32) -> CompareFailure {
    CompareFailure {
        code,
        message: message.into(),
        exit_code,
    }
}
fn io(error: impl std::fmt::Display) -> CompareFailure {
    fail("os_error", error.to_string(), 2)
}
fn item(path: &Path) -> Result<Value, CompareFailure> {
    serde_json::to_value(artifact(path).map_err(io)?).map_err(io)
}
fn read(path: &Path) -> Result<Value, CompareFailure> {
    serde_json::from_slice(&fs::read(path).map_err(io)?).map_err(io)
}
fn bound(value: &Value, base: &Path) -> Result<Value, CompareFailure> {
    let path = value["path"]
        .as_str()
        .ok_or_else(|| fail("artifact_schema", "Expected path and SHA-256.", 2))?;
    let sha = value["sha256"]
        .as_str()
        .ok_or_else(|| fail("artifact_schema", "Expected path and SHA-256.", 2))?;
    if sha.len() != 64
        || !sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(fail("artifact_schema", "Expected lowercase SHA-256.", 2));
    }
    let source = Path::new(path);
    let source = if source.is_absolute() {
        source.to_path_buf()
    } else {
        base.join(source)
    };
    let source = source.canonicalize().map_err(io)?;
    let exact = Artifact {
        path: source,
        sha256: sha.to_owned(),
    };
    verify(&exact).map_err(|_| {
        fail(
            "artifact_changed",
            format!("Artifact changed or disappeared: {}", exact.path.display()),
            5,
        )
    })?;
    serde_json::to_value(exact).map_err(io)
}
fn image(value: &Value) -> Result<RgbaImage, CompareFailure> {
    let path = value["path"]
        .as_str()
        .ok_or_else(|| fail("artifact_schema", "Missing image path.", 2))?;
    let image = image::ImageReader::open(path)
        .map_err(io)?
        .decode()
        .map_err(|e| fail("image_unreadable", e.to_string(), 2))?;
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 || width > 4096 || height > 4096 {
        return Err(fail(
            "image_limit",
            "Comparison images must be at most 4096 pixels per dimension.",
            2,
        ));
    }
    Ok(image.to_rgba8())
}
fn mask(image: &RgbaImage) -> Vec<bool> {
    image.pixels().map(|p| p[3] > 127).collect()
}
fn labels(reference: &Value, image: &RgbaImage) -> Result<Vec<u8>, CompareFailure> {
    let file = fs::File::open(reference["path"].as_str().unwrap()).map_err(io)?;
    let decoder = png::Decoder::new(BufReader::new(file));
    let mut reader = decoder
        .read_info()
        .map_err(|e| fail("label_image", e.to_string(), 2))?;
    let info = reader.info();
    if info.width != image.width()
        || info.height != image.height()
        || !matches!(
            info.color_type,
            png::ColorType::Grayscale | png::ColorType::Indexed
        )
        || info.bit_depth == png::BitDepth::Sixteen
    {
        return Err(fail(
            "label_image",
            "Region labels must be same-size L or P images; RGB shading is not a region label.",
            2,
        ));
    }
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| fail("label_image", "Region label image is too large.", 2))?;
    let mut decoded = vec![0; size];
    let frame = reader
        .next_frame(&mut decoded)
        .map_err(|e| fail("label_image", e.to_string(), 2))?;
    let width = frame.width as usize;
    let height = frame.height as usize;
    let bits = frame.bit_depth as usize;
    let mut output = Vec::with_capacity(width * height);
    for row in decoded[..frame.buffer_size()].chunks_exact(frame.line_size) {
        for x in 0..width {
            let value = if bits == 8 {
                row[x]
            } else {
                let shift = 8 - bits - (x * bits) % 8;
                (row[x * bits / 8] >> shift) & ((1 << bits) - 1)
            };
            output.push(value);
        }
    }
    Ok(output)
}
fn erode(mask: &[bool], width: usize, height: usize) -> Vec<bool> {
    let mut output = vec![false; mask.len()];
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            let i = y * width + x;
            output[i] = mask[i] && mask[i - 1] && mask[i + 1] && mask[i - width] && mask[i + width];
        }
    }
    output
}
fn distance_line(values: &[f64]) -> Vec<f64> {
    let n = values.len();
    let mut sites = vec![0usize; n];
    let mut cuts = vec![0.0; n + 1];
    let mut level = 0usize;
    sites[0] = 0;
    cuts[0] = f64::NEG_INFINITY;
    cuts[1] = f64::INFINITY;
    for q in 1..n {
        let intersection = |p: usize| {
            (values[q] + (q * q) as f64 - values[p] - (p * p) as f64) / (2 * (q - p)) as f64
        };
        let mut cut = intersection(sites[level]);
        while cut <= cuts[level] {
            level -= 1;
            cut = intersection(sites[level]);
        }
        level += 1;
        sites[level] = q;
        cuts[level] = cut;
        cuts[level + 1] = f64::INFINITY;
    }
    let mut result = vec![0.0; n];
    level = 0;
    for (q, value) in result.iter_mut().enumerate() {
        while cuts[level + 1] < q as f64 {
            level += 1;
        }
        let distance = q as f64 - sites[level] as f64;
        *value = distance * distance + values[sites[level]];
    }
    result
}
fn distances(mask: &[bool], width: usize, height: usize) -> Vec<f64> {
    let mut vertical = vec![0.0; mask.len()];
    for x in 0..width {
        let column: Vec<f64> = (0..height)
            .map(|y| if mask[y * width + x] { 0.0 } else { 1e18 })
            .collect();
        for (y, distance) in distance_line(&column).into_iter().enumerate() {
            vertical[y * width + x] = distance;
        }
    }
    let mut result = vec![0.0; mask.len()];
    for y in 0..height {
        let row = distance_line(&vertical[y * width..(y + 1) * width]);
        for (x, distance) in row.into_iter().enumerate() {
            result[y * width + x] = distance.sqrt();
        }
    }
    result
}
pub fn region_metrics(
    a: &[u8],
    b: &[u8],
    am: &[bool],
    bm: &[bool],
    width: usize,
    height: usize,
) -> Value {
    if a.len() != width * height || b.len() != a.len() || am.len() != a.len() || bm.len() != a.len()
    {
        return json!({"state":"unknown","reason":"Label dimensions disagree with silhouettes."});
    }
    if a.iter().zip(am).any(|(&id, &inside)| (id > 0) != inside)
        || b.iter().zip(bm).any(|(&id, &inside)| (id > 0) != inside)
    {
        return json!({"state":"unknown","reason":"Labels must use zero only outside the silhouette and positive IDs inside."});
    }
    let common: Vec<bool> = am
        .iter()
        .zip(bm)
        .map(|(&left, &right)| left && right)
        .collect();
    let interior = erode(&common, width, height);
    let ids: BTreeSet<u8> = a.iter().chain(b).copied().filter(|id| *id > 0).collect();
    let mut regions = serde_json::Map::new();
    for id in ids {
        let aa: Vec<bool> = a
            .iter()
            .zip(&common)
            .map(|(&value, &inside)| inside && value == id)
            .collect();
        let bb: Vec<bool> = b
            .iter()
            .zip(&common)
            .map(|(&value, &inside)| inside && value == id)
            .collect();
        let union = aa.iter().zip(&bb).filter(|(x, y)| **x || **y).count();
        let overlap = aa.iter().zip(&bb).filter(|(x, y)| **x && **y).count();
        let ae = erode(&aa, width, height);
        let be = erode(&bb, width, height);
        let ab: Vec<bool> = aa
            .iter()
            .zip(&ae)
            .zip(&interior)
            .map(|((&inside, &eroded), &common)| inside && !eroded && common)
            .collect();
        let ba: Vec<bool> = bb
            .iter()
            .zip(&be)
            .zip(&interior)
            .map(|((&inside, &eroded), &common)| inside && !eroded && common)
            .collect();
        let boundary = if ab.iter().any(|v| *v) && ba.iter().any(|v| *v) {
            let da = distances(&ab, width, height);
            let db = distances(&ba, width, height);
            let amean = db
                .iter()
                .zip(&ab)
                .filter_map(|(d, active)| active.then_some(*d))
                .sum::<f64>()
                / ab.iter().filter(|v| **v).count() as f64;
            let bmean = da
                .iter()
                .zip(&ba)
                .filter_map(|(d, active)| active.then_some(*d))
                .sum::<f64>()
                / ba.iter().filter(|v| **v).count() as f64;
            Some((amean + bmean) / 2.0)
        } else {
            None
        };
        regions.insert(id.to_string(), json!({"iou_on_shared_foreground":if union == 0 { None } else { Some(overlap as f64 / union as f64) },"boundary_mean_distance_pixels":boundary,"boundary_state":if boundary.is_some() {"applicable"} else {"unknown_no_internal_boundary"}}));
    }
    json!({"state":"applicable","regions":regions,"units":"pixels","scope":"Declared semantic label IDs on shared foreground; excludes RGB shading and outer silhouette"})
}
fn holes(mask: &[bool], width: usize, height: usize) -> usize {
    let mut seen = vec![false; mask.len()];
    let mut count = 0;
    for origin in 0..mask.len() {
        if mask[origin] || seen[origin] {
            continue;
        }
        let mut queue = VecDeque::from([origin]);
        seen[origin] = true;
        let mut size = 0;
        let mut border = false;
        while let Some(index) = queue.pop_front() {
            size += 1;
            let x = index % width;
            let y = index / width;
            if x == 0 || y == 0 || x + 1 == width || y + 1 == height {
                border = true;
            }
            let neighbors = [
                (x > 0).then_some(index.saturating_sub(1)),
                (x + 1 < width).then_some(index + 1),
                (y > 0).then_some(index.saturating_sub(width)),
                (y + 1 < height).then_some(index + width),
            ];
            for neighbor in neighbors.into_iter().flatten() {
                if !mask[neighbor] && !seen[neighbor] {
                    seen[neighbor] = true;
                    queue.push_back(neighbor);
                }
            }
        }
        if !border && size >= 4 {
            count += 1;
        }
    }
    count
}
pub fn metrics(a: &RgbaImage, b: &RgbaImage, registered: bool) -> Value {
    let mut reasons = Vec::new();
    if !registered {
        reasons.push(
            "missing_registration: provide hash-bound render sidecars with identical cameras"
                .to_owned(),
        );
    }
    if a.dimensions() != b.dimensions() {
        reasons.push("dimensions_differ: render with the same camera and image size".to_owned());
    }
    for (name, image) in [("reference", a), ("candidate", b)] {
        let mask = mask(image);
        let visible = mask.iter().filter(|v| **v).count();
        if visible == 0 {
            reasons.push(format!("{name}_empty: no foreground alpha"));
        } else if visible == mask.len() {
            reasons.push(format!(
                "{name}_opaque: provide a transparent render or an explicit foreground mask"
            ));
        }
    }
    if !reasons.is_empty() {
        return json!({"state":"unknown","reasons":reasons,"units":"pixels","silhouette_iou":null});
    }
    let am = mask(a);
    let bm = mask(b);
    let (width, height) = a.dimensions();
    let mut intersection = 0;
    let mut union = 0;
    let mut difference = 0;
    let mut an = 0;
    let mut bn = 0;
    let mut ax = 0.0;
    let mut ay = 0.0;
    let mut bx = 0.0;
    let mut by = 0.0;
    for (index, (&left, &right)) in am.iter().zip(&bm).enumerate() {
        let x = (index % (width as usize)) as f64;
        let y = (index / (width as usize)) as f64;
        if left {
            an += 1;
            ax += x;
            ay += y;
        }
        if right {
            bn += 1;
            bx += x;
            by += y;
        }
        if left && right {
            intersection += 1;
        }
        if left || right {
            union += 1;
        }
        if left != right {
            difference += 1;
        }
    }
    json!({"state":"applicable","units":"pixels","silhouette_iou":(intersection as f64)/(union as f64),"reference_foreground_pixels":an,"candidate_foreground_pixels":bn,"centroid_delta_xy_pixels":[bx/(bn as f64)-ax/(an as f64),by/(bn as f64)-ay/(an as f64)],"reference_visible_holes":holes(&am,width as usize,height as usize),"candidate_visible_holes":holes(&bm,width as usize,height as usize),"opening_method":"enclosed background components of at least 4 pixels; not 3D topology","different_pixels":difference})
}
fn camera_state(image_ref: &Value, sidecar: &Value) -> Result<(Value, Value), CompareFailure> {
    let data = read(Path::new(sidecar["path"].as_str().unwrap()))?;
    let image_path = Path::new(image_ref["path"].as_str().unwrap())
        .canonicalize()
        .map_err(io)?;
    let entries: Vec<&Value> = data["views"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["sha256"] == image_ref["sha256"]
                && entry["file"]
                    .as_str()
                    .and_then(|p| Path::new(p).canonicalize().ok())
                    .is_some_and(|p| p == image_path)
        })
        .collect();
    if entries.len() != 1 {
        return Err(fail(
            "render_binding",
            "Image is not uniquely bound to its render sidecar.",
            5,
        ));
    }
    let cameras = &data["cameras"];
    if cameras["schema"] != "3dp/cameras/1"
        || cameras["frame"] != "blender-z-up"
        || !matches!(cameras["units"].as_str(), Some("mm" | "model"))
        || cameras["pixel_aspect"] != json!([1, 1])
    {
        return Err(fail(
            "camera_contract",
            "Render sidecar lacks a supported camera contract.",
            2,
        ));
    }
    let view = entries[0]["view"].as_str().unwrap_or("");
    let state = &cameras["views"][view];
    if !state.is_object() {
        return Err(fail(
            "camera_contract",
            "Render sidecar lacks the image camera.",
            2,
        ));
    }
    let matrix = &state["matrix_world"];
    if !matrix.as_array().is_some_and(|rows| {
        rows.len() == 4
            && rows.iter().all(|r| {
                r.as_array().is_some_and(|v| {
                    v.len() == 4 && v.iter().all(|n| n.as_f64().is_some_and(f64::is_finite))
                })
            })
    }) {
        return Err(fail("camera_contract", "Invalid camera matrix.", 2));
    }
    if !matches!(state["type"].as_str(), Some("ORTHO" | "PERSP"))
        || state.get("direction").is_none()
    {
        return Err(fail(
            "camera_contract",
            "Render sidecar lacks a supported projection and view direction.",
            2,
        ));
    }
    for key in [
        "ortho_scale",
        "lens",
        "sensor_width",
        "sensor_height",
        "clip_start",
        "clip_end",
    ] {
        if !state[key]
            .as_f64()
            .is_some_and(|v| v.is_finite() && v > 0.0)
        {
            return Err(fail(
                "camera_contract",
                format!("Invalid camera parameter: {key}"),
                2,
            ));
        }
    }
    let img = image(image_ref)?;
    if cameras["image_size"] != json!([img.width(), img.height()]) {
        return Err(fail(
            "camera_contract",
            "Image size disagrees with bound camera.",
            2,
        ));
    }
    Ok((cameras.clone(), state.clone()))
}
fn close_json(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x
            .as_f64()
            .zip(y.as_f64())
            .is_some_and(|(x, y)| (x - y).abs() <= 1e-5),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| close_json(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| close_json(v, w)))
        }
        _ => a == b,
    }
}
pub fn registered_pair(
    a: &Value,
    b: &Value,
    reference_sidecar: Option<&Value>,
    candidate_sidecar: Option<&Value>,
) -> Result<bool, CompareFailure> {
    let (Some(reference), Some(candidate)) = (reference_sidecar, candidate_sidecar) else {
        return Ok(false);
    };
    let (ac, as_) = camera_state(a, reference)?;
    let (bc, bs) = camera_state(b, candidate)?;
    for key in ["frame", "units", "image_size", "pixel_aspect"] {
        if ac[key] != bc[key] {
            return Ok(false);
        }
    }
    Ok(close_json(&as_, &bs))
}
fn panels(
    a: &RgbaImage,
    b: &RgbaImage,
    directory: &Path,
    prefix: &str,
) -> Result<Value, CompareFailure> {
    if a.dimensions() != b.dimensions() {
        return Ok(json!({}));
    }
    let (w, h) = a.dimensions();
    let mut pair = RgbaImage::new(w * 2, h);
    let mut overlay = RgbaImage::new(w, h);
    let mut difference = RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let left = *a.get_pixel(x, y);
            let right = *b.get_pixel(x, y);
            pair.put_pixel(x, y, left);
            pair.put_pixel(x + w, y, right);
            let am = left[3] > 127;
            let bm = right[3] > 127;
            let color = match (am, bm) {
                (true, true) => Rgba([110, 110, 110, 255]),
                (true, false) => Rgba([30, 150, 240, 255]),
                (false, true) => Rgba([230, 75, 100, 255]),
                _ => Rgba([235, 235, 235, 255]),
            };
            overlay.put_pixel(x, y, color);
            difference.put_pixel(
                x,
                y,
                if am != bm {
                    color
                } else {
                    Rgba([235, 235, 235, 255])
                },
            );
        }
    }
    let mut result = serde_json::Map::new();
    for (name, image) in [
        ("pair", pair),
        ("overlay", overlay),
        ("difference", difference),
    ] {
        let path = directory.join(format!("{prefix}-{name}.png"));
        image.save(&path).map_err(io)?;
        result.insert(name.to_owned(), item(&path)?);
    }
    Ok(Value::Object(result))
}
fn escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}
pub fn report(manifest: &Path, output: &Path) -> Result<Value, CompareFailure> {
    if fs::metadata(manifest).map_err(io)?.len() > 8 * 1024 * 1024 {
        return Err(fail(
            "manifest_limit",
            format!("Manifest exceeds 8 MiB: {}", manifest.display()),
            2,
        ));
    }
    let spec = read(manifest)?;
    let binding = item(manifest)?;
    if spec["schema"] != "3dp/comparison/1" {
        return Err(fail("comparison_schema", "Expected 3dp/comparison/1.", 2));
    }
    let views = spec
        .get("views")
        .cloned()
        .unwrap_or_else(|| json!(["front", "back", "left", "right", "three_quarter"]));
    let views = views
        .as_array()
        .ok_or_else(|| fail("comparison_views", "Name 1–6 unique canonical views.", 2))?;
    let mut seen = HashSet::new();
    if !(1..=6).contains(&views.len())
        || !views.iter().all(|v| {
            v.as_str().is_some_and(|name| {
                matches!(
                    name,
                    "front" | "back" | "left" | "right" | "top" | "three_quarter"
                ) && seen.insert(name)
            })
        })
    {
        return Err(fail(
            "comparison_views",
            "Name 1–6 unique canonical views.",
            2,
        ));
    }
    let output = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir().map_err(io)?.join(output)
    };
    if output.exists() {
        return Err(fail(
            "comparison_exists",
            "Use a new comparison directory.",
            5,
        ));
    }
    let base = manifest
        .canonicalize()
        .map_err(io)?
        .parent()
        .unwrap()
        .to_path_buf();
    let mut prepared = Vec::<(String, Value, Value, RgbaImage, RgbaImage, bool)>::new();
    let mut missing = Vec::new();
    for view in views {
        let name = view.as_str().unwrap();
        if spec["reference"][name].is_null() || spec["candidate"][name].is_null() {
            missing.push(name.to_owned());
            continue;
        }
        let a = bound(&spec["reference"][name], &base)?;
        let b = bound(&spec["candidate"][name], &base)?;
        let ref_side = spec
            .get("reference_render")
            .filter(|v| !v.is_null())
            .map(|v| bound(v, &base))
            .transpose()?;
        let cand_side = spec
            .get("candidate_render")
            .filter(|v| !v.is_null())
            .map(|v| bound(v, &base))
            .transpose()?;
        let registered = registered_pair(&a, &b, ref_side.as_ref(), cand_side.as_ref())?;
        let left = image(&a)?;
        let right = image(&b)?;
        prepared.push((name.to_owned(), a, b, left, right, registered));
    }
    fs::create_dir(&output).map_err(io)?;
    let mut results = serde_json::Map::new();
    let mut rows = String::new();
    for (view, a, b, left, right, registered) in prepared {
        let shape = metrics(&left, &right, registered);
        let images = panels(&left, &right, &output, &view)?;
        let mut colour = json!({"state":"unknown","reason":"No semantic region-label images; RGB is not material evidence."});
        if shape["state"] == "applicable" && !spec["labels"][&view].is_null() {
            let label_input = &spec["labels"][&view];
            let la = bound(&label_input["reference"], &base)?;
            let lb = bound(&label_input["candidate"], &base)?;
            colour = region_metrics(
                &labels(&la, &left)?,
                &labels(&lb, &right)?,
                &mask(&left),
                &mask(&right),
                left.width() as usize,
                left.height() as usize,
            );
        }
        let mut crops = Vec::new();
        if let Some(requested) = spec["crops"][&view].as_array() {
            if requested.len() > 16 {
                return Err(fail("crop_limit", "At most 16 detail crops per view.", 2));
            }
            let mut names = HashSet::new();
            for crop in requested {
                let name = crop["name"].as_str().unwrap_or("");
                let box_ = crop["box"].as_array();
                if name.is_empty()
                    || name.len() > 48
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    || !names.insert(name)
                    || box_.is_none_or(|v| v.len() != 4)
                    || left.dimensions() != right.dimensions()
                {
                    return Err(fail(
                        "crop_bounds",
                        "Use unique named pixel crops within both images.",
                        2,
                    ));
                }
                let box_ = box_.unwrap();
                let coordinates: Vec<u32> = box_
                    .iter()
                    .map(|v| v.as_u64().and_then(|v| u32::try_from(v).ok()))
                    .collect::<Option<_>>()
                    .ok_or_else(|| fail("crop_bounds", "Use integer pixel crops.", 2))?;
                let [x0, y0, x1, y1] = <[u32; 4]>::try_from(coordinates).unwrap();
                if !(x0 < x1 && y0 < y1 && x1 <= left.width() && y1 <= left.height()) {
                    return Err(fail(
                        "crop_bounds",
                        "Use unique named pixel crops within both images.",
                        2,
                    ));
                }
                let ac = image::imageops::crop_imm(&left, x0, y0, x1 - x0, y1 - y0).to_image();
                let bc = image::imageops::crop_imm(&right, x0, y0, x1 - x0, y1 - y0).to_image();
                crops.push(json!({"name":name,"box_pixels":box_,"shape":metrics(&ac,&bc,registered),"images":panels(&ac,&bc,&output,&format!("{view}-{name}"))?}));
            }
        } else if !spec["crops"][&view].is_null() {
            return Err(fail("crop_limit", "At most 16 detail crops per view.", 2));
        }
        let short = json!({"shape":shape,"colour":colour});
        rows.push_str(&format!(
            "<h2>{}</h2><pre>{}</pre>",
            escaped(&view),
            escaped(&serde_json::to_string_pretty(&short).map_err(io)?)
        ));
        for section in std::iter::once(&images).chain(crops.iter().map(|c| &c["images"])) {
            for (_, asset) in section.as_object().into_iter().flat_map(|m| m.iter()) {
                let filename = Path::new(asset["path"].as_str().unwrap())
                    .file_name()
                    .unwrap()
                    .to_string_lossy();
                rows.push_str(&format!(
                    "<figure><figcaption>{}</figcaption><img src=\"{}\"></figure>",
                    escaped(&filename),
                    escaped(&filename)
                ));
            }
        }
        results.insert(view,json!({"reference":a,"candidate":b,"registered":registered,"shape":shape,"colour":colour,"images":images,"crops":crops}));
    }
    let data = json!({"schema":"3dp/comparison-result/1","input":binding,"views":results,"missing_views":missing,"scope":"Image diagnostics only; no likeness, material or manufacturing approval"});
    write_json(&output.join("metrics.json"), &data).map_err(io)?;
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>Mesh comparison</title><style>body{{font:16px system-ui;max-width:1100px;margin:24px auto;background:#eee}}img{{max-width:100%;background:#ccc}}pre{{white-space:pre-wrap}}figure{{margin:12px 0}}</style><h1>Mesh comparison</h1><p>Blue: reference only. Red: candidate only. Grey: overlap. No automatic approval.</p><p>Missing views: {}</p>{rows}",
        escaped(&if missing.is_empty() {
            "none".to_owned()
        } else {
            missing.join(", ")
        })
    );
    let page = output.join("review.html");
    use std::io::Write;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&page)
        .map_err(io)?
        .write_all(html.as_bytes())
        .map_err(io)?;
    Ok(json!({"metrics":item(&output.join("metrics.json"))?,"page":item(&page)?}))
}
