//! Signed camera-depth pictures from two bound observations, not surface displacement.
use super::*;

const BAND: u32 = 64;
const MIN_PREVIEW_WIDTH: u32 = 512;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoundObservationView {
    pub observation: PathBuf,
    pub manifest_sha256: String,
    pub model: ModelBinding,
    pub view: String,
}
impl BoundObservationView {
    fn validate(&self) -> ModelResult<()> {
        self.model.validate()?;
        valid_id(&self.view)?;
        if self.observation.as_os_str().is_empty() || !valid_digest(&self.manifest_sha256) {
            return Err(invalid(
                "before",
                "Require an observation directory and exact manifest SHA-256.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonRequest {
    pub id: String,
    pub before: BoundObservationView,
    pub after_view: String,
    pub display_range_mm: f64,
}
impl ComparisonRequest {
    pub fn validate_request(&self) -> ModelResult<()> {
        valid_id(&self.id)?;
        valid_id(&self.after_view)?;
        self.before.validate()?;
        display_range(self.display_range_mm)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonRecord {
    pub id: String,
    pub before: BoundObservationView,
    /// Refers to a view in this same hashed manifest, avoiding a circular manifest hash.
    pub after_view: String,
    pub after_model: ModelBinding,
    pub camera: Camera,
    pub mode: String,
    pub display_range_mm: f64,
    pub delta_mm: ArtifactRef,
    pub visibility: ArtifactRef,
    pub image: ArtifactRef,
    pub metadata: Value,
}
impl ComparisonRecord {
    pub(super) fn validate(
        &self,
        manifest: &ObservationManifest,
        limits: &ObservationLimits,
    ) -> ModelResult<()> {
        valid_id(&self.id)?;
        self.before.validate()?;
        display_range(self.display_range_mm)?;
        let after = selected_view(manifest, &self.after_view)?;
        if self.after_model != manifest.model
            || self.camera != after.camera
            || self.mode != visibility_mode(after)?
        {
            return Err(invalid(
                "comparisons",
                "Comparison after binding disagrees with its enclosing observation.",
            ));
        }
        let (pixels, _, _, _) = dimensions(&self.camera, limits)?;
        self.delta_mm
            .validate("f32le", Some(checked_bytes(pixels, 4)?))?;
        self.visibility.validate("u8", Some(pixels))?;
        self.image.validate("png", None)?;
        let bytes = self
            .delta_mm
            .byte_length
            .checked_add(self.visibility.byte_length)
            .and_then(|n| n.checked_add(self.image.byte_length))
            .ok_or_else(|| budget("Comparison artifact size overflow."))?;
        if bytes > limits.max_output_bytes {
            return Err(budget("Comparison artifacts exceed read budget."));
        }
        Ok(())
    }

    pub(super) fn summary(&self, destination: &Path) -> Value {
        json!({"id":self.id,"before":self.before,"after_view":self.after_view,"after_model":self.after_model,
            "camera":self.camera,"mode":self.mode,"display_range_mm":self.display_range_mm,
            "delta_mm":self.delta_mm,"visibility":self.visibility,"image":destination.join(&self.image.path),
            "image_sha256":self.image.sha256,"metadata":self.metadata})
    }
}

impl ObservationWriter {
    /// Add a comparison only after the after_view has been staged. Any error poisons publication.
    pub fn add_comparison(&mut self, request: &ComparisonRequest) -> ModelResult<()> {
        if self.failed {
            return Err(invalid(
                "comparisons",
                "Observation already contains a failed operation.",
            ));
        }
        self.failed = true;
        let result = self.add_comparison_inner(request);
        if result.is_ok() {
            self.failed = false;
        }
        result
    }

    fn add_comparison_inner(&mut self, request: &ComparisonRequest) -> ModelResult<()> {
        use image::ImageEncoder;
        request.validate_request()?;
        if self.manifest.views.iter().any(|v| v.id == request.id)
            || self.manifest.sections.iter().any(|v| v.id == request.id)
            || self.manifest.comparisons.iter().any(|v| v.id == request.id)
        {
            return Err(invalid(
                "comparisons",
                "View/section/comparison IDs must be unique.",
            ));
        }
        if self.manifest.views.len()
            + self.manifest.sections.len()
            + self.manifest.comparisons.len()
            >= self.limits.max_views
        {
            return Err(budget("Too many views, sections and comparisons."));
        }
        let before_manifest = read_manifest(
            &request.before.observation,
            &request.before.manifest_sha256,
            &request.before.model,
            &self.limits,
        )?;
        let before = selected_view(&before_manifest, &request.before.view)?;
        let after = selected_view(&self.manifest, &request.after_view)?.clone();
        before.validate(&self.limits)?;
        after.validate(&self.limits)?;
        if before.camera != after.camera {
            return Err(invalid(
                "camera",
                "Depth comparison requires identical cameras, dimensions and clipping planes.",
            ));
        }
        let mode = visibility_mode(before)?;
        if mode != visibility_mode(&after)? {
            return Err(invalid(
                "mode",
                "Depth comparison requires the same visibility mode (neutral or source_colour).",
            ));
        }
        let (pixels, width, height, rgba_bytes) = dimensions(&after.camera, &self.limits)?;
        // Bound actual selected reads, including PNG/normals/face tables verified by the shared reader.
        let read_bytes = before
            .artifacts()
            .into_iter()
            .chain(after.artifacts())
            .try_fold(0u64, |n, a| {
                n.checked_add(a.byte_length)
                    .ok_or_else(|| budget("Comparison read size overflow."))
            })?;
        if read_bytes > self.limits.max_output_bytes {
            return Err(budget(
                "Combined comparison input artifacts exceed max_output_bytes read budget.",
            ));
        }
        // Four input f32/u32 arrays + delta + mask + labelled RGBA. No face-table allocation.
        let working = checked_bytes(pixels, 21)?
            .checked_add(rgba_bytes)
            .and_then(|n| n.checked_add(128 * 1024))
            .ok_or_else(|| budget("Comparison allocation size overflow."))?;
        if working > self.limits.max_output_bytes {
            return Err(budget(
                "Comparison working buffers exceed max_output_bytes allocation budget.",
            ));
        }
        let a = read_depth(&request.before.observation, before, &self.limits)?;
        let b = read_depth(&self.stage, &after, &self.limits)?;
        let mut delta = zeroed(checked_bytes(pixels, 4)?)?;
        let mut mask = zeroed(pixels)?;
        let mut rgba = zeroed(rgba_bytes)?;
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[24, 24, 24, 255]);
        }
        for i in 0..mask.len() {
            let (ai, ad) = sample(&a, i, before.face_count)?;
            let (bi, bd) = sample(&b, i, after.face_count)?;
            mask[i] = match (ai != 0, bi != 0) {
                (false, false) => 0,
                (true, true) => 1,
                (true, false) => 2,
                (false, true) => 3,
            };
            let difference = if mask[i] == 1 { bd - ad } else { 0. };
            if !difference.is_finite() {
                return Err(invalid("depth_mm", "Camera-depth difference is nonfinite."));
            }
            delta[i * 4..i * 4 + 4].copy_from_slice(&difference.to_le_bytes());
            let x = i as u64 % u64::from(after.camera.width);
            let y = i as u64 / u64::from(after.camera.width) + u64::from(BAND);
            let offset = ((y * u64::from(width) + x) * 4) as usize;
            rgba[offset..offset + 4].copy_from_slice(&colour(
                mask[i],
                difference,
                request.display_range_mm,
            ));
        }
        let lines = [
            "CAMERA DEPTH CHANGE MM / AFTER-BEFORE".to_owned(),
            format!(
                "BLUE=-{:.3E} RED=+{:.3E}",
                request.display_range_mm, request.display_range_mm
            ),
            "INVALID: BLACK=NEITHER YELLOW=BEFORE MAGENTA=AFTER".into(),
            "NOT DISPLACEMENT / NO CORRESPONDENCE".into(),
        ];
        for (i, line) in lines.iter().enumerate() {
            text(&mut rgba, width, 4, 3 + i as u32 * 15, line);
        }
        let delta_mm = self.artifact("f32le", |out| {
            out.write_all(&delta)
                .map_err(|e| io_error(Path::new("delta_mm"), e))
        })?;
        let visibility = self.artifact("u8", |out| {
            out.write_all(&mask)
                .map_err(|e| io_error(Path::new("visibility"), e))
        })?;
        let image = self.artifact("png", |out| {
            image::codecs::png::PngEncoder::new(out)
                .write_image(&rgba, width, height, image::ExtendedColorType::Rgba8)
                .map_err(|e| {
                    if e.to_string().contains("observation_output_budget_exceeded") {
                        budget("Comparison PNG exceeds output budget.")
                    } else {
                        invalid("comparisons", format!("PNG encoding failed: {e}"))
                    }
                })
        })?;
        let mut binding = request.before.clone();
        // Persist an unambiguous absolute locator; manifest and every input were verified above.
        binding.observation = fs::canonicalize(&binding.observation)
            .map_err(|e| io_error(&binding.observation, e))?;
        let record = ComparisonRecord {
            id: request.id.clone(),
            before: binding,
            after_view: request.after_view.clone(),
            after_model: self.manifest.model.clone(),
            camera: after.camera.clone(),
            mode: mode.into(),
            display_range_mm: request.display_range_mm,
            delta_mm,
            visibility,
            image,
            metadata: json!({"quantity":"signed_camera_depth_change_mm","formula":"after-before",
                "scope":"not displacement; no surface correspondence","pixel_origin":"top_left",
                "delta_valid_at_visibility":1,"invalid_delta_mm":0,
                "source_depth":{"encoding":"f32 camera-forward mm saved per view; delta_mm is f32 after-before",
                    "before_position_error_estimate_mm":before.render["position_error_estimate_mm"],
                    "after_position_error_estimate_mm":after.render["position_error_estimate_mm"],
                    "before_precision_scope":before.render["precision_scope"],
                    "after_precision_scope":after.render["precision_scope"],
                    "certified_bound":false},
                "visibility":{"0":"neither","1":"both_foreground","2":"before_only","3":"after_only"},
                "display":{"width":width,"height":height,"data_rect":[0,BAND,after.camera.width,after.camera.height],
                    "saturation":"symmetric +/- display_range_mm; raw delta unchanged",
                    "negative":"blue","zero":"white","positive":"red","not_pickable":true},
                "before_artifacts":{"face_ids":before.face_ids,"depth_mm":before.depth_mm,"colour":before.colour},
                "after_artifacts":{"face_ids":after.face_ids,"depth_mm":after.depth_mm,"colour":after.colour}}),
        };
        record.validate(&self.manifest, &self.limits)?;
        self.manifest.comparisons.push(record);
        Ok(())
    }

    /// Catch changed or removed before inputs even if they change after comparison computation.
    pub(super) fn revalidate_comparison_inputs(&self) -> ModelResult<()> {
        for comparison in &self.manifest.comparisons {
            let input = &comparison.before;
            let manifest = read_manifest(
                &input.observation,
                &input.manifest_sha256,
                &input.model,
                &self.limits,
            )?;
            let view = selected_view(&manifest, &input.view)?;
            for artifact in view.artifacts() {
                verified_range(
                    &input.observation.join(&artifact.path),
                    artifact,
                    0,
                    0,
                    self.limits.max_output_bytes,
                )?;
            }
            // The staged after input is also immutable at publication, not just at calculation.
            let after = selected_view(&self.manifest, &comparison.after_view)?;
            for artifact in after.artifacts() {
                verified_range(
                    &self.stage.join(&artifact.path),
                    artifact,
                    0,
                    0,
                    self.limits.max_output_bytes,
                )?;
            }
        }
        Ok(())
    }
}

fn selected_view<'a>(manifest: &'a ObservationManifest, id: &str) -> ModelResult<&'a ViewRecord> {
    manifest
        .views
        .iter()
        .find(|v| v.id == id)
        .ok_or_else(|| invalid("view", "Unknown observation surface view."))
}
fn display_range(range: f64) -> ModelResult<()> {
    if !range.is_finite() || range <= 0. {
        return Err(invalid(
            "display_range_mm",
            "Display range must be explicit, positive and finite.",
        ));
    }
    Ok(())
}
pub(super) fn visibility_mode(view: &ViewRecord) -> ModelResult<&str> {
    let mode = view.render["mode"].as_str().unwrap_or_default();
    if !matches!(mode, "neutral" | "source_colour")
        || view.render["depth_units"] != "positive_camera_forward_mm"
        || view.render["pixel_origin"] != "top_left"
        || view.render["samples"] != 1
        || view.render["lod"] != false
        || view.render["width"] != view.camera.width
        || view.render["height"] != view.camera.height
        || view.render["camera"]
            != serde_json::to_value(&view.camera).map_err(|e| invalid("camera", e.to_string()))?
    {
        return Err(invalid(
            "mode",
            "Saved view has an unsupported or inconsistent visibility/depth contract.",
        ));
    }
    Ok(mode)
}
fn dimensions(camera: &Camera, limits: &ObservationLimits) -> ModelResult<(u64, u32, u32, u64)> {
    camera.frame()?;
    let pixels = u64::from(camera.width) * u64::from(camera.height);
    let width = camera.width.max(MIN_PREVIEW_WIDTH);
    let height = camera
        .height
        .checked_add(BAND)
        .ok_or_else(|| budget("Annotated comparison height overflow."))?;
    let preview_pixels = u64::from(width) * u64::from(height);
    if pixels > limits.max_pixels || preview_pixels > limits.max_pixels {
        return Err(budget(
            "Comparison data or annotated PNG exceeds max_pixels.",
        ));
    }
    Ok((pixels, width, height, checked_bytes(preview_pixels, 4)?))
}
fn zeroed(bytes: u64) -> ModelResult<Vec<u8>> {
    let len =
        usize::try_from(bytes).map_err(|_| budget("Comparison buffer exceeds address space."))?;
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| budget("Comparison buffer allocation refused."))?;
    data.resize(len, 0);
    Ok(data)
}
struct DepthBytes {
    ids: Vec<u8>,
    depths: Vec<u8>,
}
fn read_depth(
    directory: &Path,
    view: &ViewRecord,
    limits: &ObservationLimits,
) -> ModelResult<DepthBytes> {
    view.validate(limits)?;
    let png = verified_range(
        &directory.join(&view.colour.path),
        &view.colour,
        0,
        24,
        limits.max_output_bytes,
    )?;
    validate_png_header(&png, view.camera.width, view.camera.height)?;
    for artifact in [&view.normals_world, &view.face_table] {
        verified_range(
            &directory.join(&artifact.path),
            artifact,
            0,
            0,
            limits.max_output_bytes,
        )?;
    }
    let len = usize::try_from(view.face_ids.byte_length)
        .map_err(|_| budget("Depth data exceeds address space."))?;
    let ids = verified_range(
        &directory.join(&view.face_ids.path),
        &view.face_ids,
        0,
        len,
        limits.max_output_bytes,
    )?;
    let depths = verified_range(
        &directory.join(&view.depth_mm.path),
        &view.depth_mm,
        0,
        len,
        limits.max_output_bytes,
    )?;
    Ok(DepthBytes { ids, depths })
}
fn sample(bytes: &DepthBytes, i: usize, face_count: u64) -> ModelResult<(u32, f32)> {
    let id = u32::from_le_bytes(bytes.ids[i * 4..i * 4 + 4].try_into().unwrap());
    let depth = f32::from_le_bytes(bytes.depths[i * 4..i * 4 + 4].try_into().unwrap());
    if u64::from(id) > face_count
        || !depth.is_finite()
        || (id == 0 && depth != 0.)
        || (id != 0 && depth <= 0.)
    {
        return Err(invalid(
            "buffers",
            format!("Comparison pixel {i} has inconsistent ID/depth."),
        ));
    }
    Ok((id, depth))
}
fn colour(mask: u8, delta: f32, range: f64) -> [u8; 4] {
    match mask {
        0 => [0, 0, 0, 255],
        2 => [255, 255, 0, 255],
        3 => [255, 0, 255, 255],
        _ => {
            let t = (f64::from(delta) / range).clamp(-1., 1.);
            let fade = ((1. - t.abs()) * 255.).round() as u8;
            if t < 0. {
                [fade, fade, 255, 255]
            } else {
                [255, fade, fade, 255]
            }
        }
    }
}

// A small explicit 3x5 uppercase font: visible labels without another dependency.
pub(super) fn text(rgba: &mut [u8], width: u32, x: u32, y: u32, label: &str) {
    let height = rgba.len() as u64 / (u64::from(width) * 4);
    for (index, c) in label.chars().enumerate() {
        let rows = glyph(c);
        for (row, bits) in rows.into_iter().enumerate() {
            for column in 0..3 {
                if bits & (1 << (2 - column)) == 0 {
                    continue;
                }
                for dy in 0..2 {
                    for dx in 0..2 {
                        let px = u64::from(x) + index as u64 * 8 + column * 2 + dx;
                        let py = u64::from(y) + row as u64 * 2 + dy;
                        if px < u64::from(width) && py < height {
                            let offset = ((py * u64::from(width) + px) * 4) as usize;
                            rgba[offset..offset + 4].copy_from_slice(&[255, 255, 255, 255]);
                        }
                    }
                }
            }
        }
    }
}
fn glyph(c: char) -> [u8; 5] {
    match c {
        'A' => [2, 5, 7, 5, 5],
        'B' => [6, 5, 6, 5, 6],
        'C' => [3, 4, 4, 4, 3],
        'D' => [6, 5, 5, 5, 6],
        'E' => [7, 4, 6, 4, 7],
        'F' => [7, 4, 6, 4, 4],
        'G' => [3, 4, 5, 5, 3],
        'H' => [5, 5, 7, 5, 5],
        'I' => [7, 2, 2, 2, 7],
        'J' => [1, 1, 1, 5, 2],
        'K' => [5, 5, 6, 5, 5],
        'L' => [4, 4, 4, 4, 7],
        'M' => [5, 7, 7, 5, 5],
        'N' => [5, 7, 7, 7, 5],
        'O' => [2, 5, 5, 5, 2],
        'P' => [6, 5, 6, 4, 4],
        'Q' => [2, 5, 5, 3, 1],
        'R' => [6, 5, 6, 5, 5],
        'S' => [3, 4, 2, 1, 6],
        'T' => [7, 2, 2, 2, 2],
        'U' => [5, 5, 5, 5, 7],
        'V' => [5, 5, 5, 5, 2],
        'W' => [5, 5, 7, 7, 5],
        'X' => [5, 5, 2, 5, 5],
        'Y' => [5, 5, 2, 2, 2],
        'Z' => [7, 1, 2, 4, 7],
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 6, 2, 2, 7],
        '2' => [6, 1, 2, 4, 7],
        '3' => [6, 1, 2, 1, 6],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 6, 1, 6],
        '6' => [3, 4, 6, 5, 2],
        '7' => [7, 1, 2, 2, 2],
        '8' => [2, 5, 2, 5, 2],
        '9' => [2, 5, 3, 1, 6],
        '+' => [0, 2, 7, 2, 0],
        '-' => [0, 0, 7, 0, 0],
        '=' => [0, 7, 0, 7, 0],
        '/' => [1, 1, 2, 4, 4],
        ':' => [0, 2, 0, 2, 0],
        '.' => [0, 0, 0, 0, 2],
        _ => [0; 5],
    }
}

#[cfg(all(test, feature = "model-render"))]
mod tests;
