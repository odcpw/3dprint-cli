//! CPU review image: one saved original view with the visible pixels of a selection tinted.
//! Only exact saved face IDs decide which pixels change. Hidden or rear selected faces are
//! never revealed, and every unselected or background byte stays identical. The result is a
//! review picture, not a pickable observation; root publishes the returned bytes.
use super::*;
use crate::modeller::select::FaceSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const BAND: u32 = 64;
const MIN_PREVIEW_WIDTH: u32 = 512;
const BAND_COLOUR: [u8; 4] = [24, 24, 24, 255];
pub const TINT: [u8; 3] = [255, 0, 200];
const CHECK_EVERY: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HighlightLimits {
    /// Data pixels and annotated preview pixels, each.
    pub max_pixels: u64,
    /// Encoded original PNG bytes accepted.
    pub max_png_bytes: u64,
    /// Decoded original RGBA + annotated RGBA + one flag per face-table entry.
    pub max_working_bytes: u64,
    /// Encoded highlight PNG bytes.
    pub max_output_bytes: u64,
    pub max_elapsed_ms: u64,
    #[serde(skip)]
    pub cancellation: Option<Arc<AtomicBool>>,
}

impl Default for HighlightLimits {
    fn default() -> Self {
        Self {
            max_pixels: 4_194_304,
            max_png_bytes: 64 * 1024 * 1024,
            max_working_bytes: 256 * 1024 * 1024,
            max_output_bytes: 64 * 1024 * 1024,
            max_elapsed_ms: 30_000,
            cancellation: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SelectionHighlight {
    pub png: Vec<u8>,
    pub metadata: Value,
}

/// Tinted channel value for a selected visible pixel.
pub fn tint_channel(original: u8, tint: u8) -> u8 {
    ((2 * u32::from(original) + 3 * u32::from(tint) + 2) / 5) as u8
}

struct Clock<'a> {
    start: Instant,
    limits: &'a HighlightLimits,
}

impl Clock<'_> {
    fn check(&self) -> ModelResult<()> {
        if self
            .limits
            .cancellation
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            let mut e = ModelError::new(
                "observation_cancelled",
                "Selection highlight was cancelled.",
                130,
            );
            e.field = Some("cancellation".into());
            return Err(e);
        }
        if self.start.elapsed().as_millis() > u128::from(self.limits.max_elapsed_ms) {
            return Err(budget("Selection highlight exceeded max_elapsed_ms."));
        }
        Ok(())
    }
}

/// A bounded in-memory PNG sink; exceeding the cap aborts encoding. Retained capacity never
/// exceeds the cap: growth is amortized (doubling, at least 4 KiB) but clamped to the limit and
/// reserved exactly, so Vec's own geometric growth cannot overshoot it.
///
/// Failure is STICKY: image 0.25.10 PngEncoder never calls png::Writer::finish(), so png 0.18.1
/// writes IEND from `impl Drop for Writer` with `let _ = self.write_iend()`, discarding the error.
/// A refused trailer write would otherwise return Ok with a truncated PNG. The caller checks
/// `failed` after encoding, and every write after a refusal is refused too.
struct Capped {
    out: Vec<u8>,
    limit: u64,
    failed: bool,
}

/// The complete 12-byte PNG IEND chunk: zero length, "IEND", CRC-32 0xAE426082.
const IEND_CHUNK: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

impl Write for Capped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let over = || io::Error::other("highlight_output_budget_exceeded");
        if self.failed {
            return Err(over());
        }
        let limit = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let Some(needed) = self.out.len().checked_add(bytes.len()) else {
            self.failed = true;
            return Err(over());
        };
        if needed > limit {
            self.failed = true;
            return Err(over());
        }
        if needed > self.out.capacity() {
            let target = needed
                .max(self.out.capacity().saturating_mul(2))
                .max(4096)
                .min(limit);
            // target >= needed because needed <= limit.
            if self.out.try_reserve_exact(target - self.out.len()).is_err() {
                self.failed = true;
                return Err(over());
            }
        }
        self.out.extend_from_slice(bytes); // fits: capacity >= needed, no further growth
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn zeroed(bytes: u64) -> ModelResult<Vec<u8>> {
    let len =
        usize::try_from(bytes).map_err(|_| budget("Highlight buffer exceeds address space."))?;
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| budget("Highlight buffer allocation refused."))?;
    data.resize(len, 0);
    Ok(data)
}

fn decode_original(png: &[u8], width: u32, height: u32, bytes: u64) -> ModelResult<Vec<u8>> {
    use image::ImageDecoder;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(bytes.saturating_add(64 * 1024));
    let decoder = image::codecs::png::PngDecoder::with_limits(io::Cursor::new(png), limits)
        .map_err(|e| {
            invalid(
                "image",
                format!("Original PNG cannot be decoded within the view limits: {e}"),
            )
        })?;
    if decoder.dimensions() != (width, height) || decoder.color_type() != image::ColorType::Rgba8 {
        return Err(invalid(
            "image",
            format!(
                "Original PNG is {:?} {:?}; the saved view requires {width}x{height} Rgba8.",
                decoder.dimensions(),
                decoder.color_type()
            ),
        ));
    }
    if decoder.total_bytes() != bytes {
        return Err(invalid(
            "image",
            "Original PNG decoded size disagrees with the view.",
        ));
    }
    let mut rgba = zeroed(bytes)?;
    decoder
        .read_image(&mut rgba)
        .map_err(|e| invalid("image", format!("Original PNG decoding failed: {e}")))?;
    Ok(rgba)
}

pub fn render_selection_highlight(
    view: &VerifiedView,
    selection: &FaceSet,
    selection_model: &ModelBinding,
    original_png: &[u8],
    limits: &HighlightLimits,
) -> ModelResult<SelectionHighlight> {
    let clock = Clock {
        start: Instant::now(),
        limits,
    };
    clock.check()?;
    if selection_model != &view.model {
        return Err(conflict(
            "model",
            "The selection is bound to a different model revision than the saved view.",
        ));
    }
    if original_png.len() as u64 > limits.max_png_bytes {
        return Err(budget("Original PNG exceeds max_png_bytes."));
    }
    if crate::evidence::digest_bytes(original_png) != view.image_sha256 {
        return Err(conflict(
            "image",
            "The supplied PNG is not the saved view's original image.",
        ));
    }
    let (w, h) = (view.camera.width, view.camera.height);
    let pixels = u64::from(w) * u64::from(h);
    if view.face_ids.len() as u64 != pixels || view.depth_mm.len() as u64 != pixels {
        return Err(invalid(
            "buffers",
            "Saved ID/depth buffers disagree with the view dimensions.",
        ));
    }
    let preview_w = w.max(MIN_PREVIEW_WIDTH);
    let preview_h = h
        .checked_add(BAND)
        .ok_or_else(|| budget("Highlight preview height overflow."))?;
    let preview_pixels = u64::from(preview_w) * u64::from(preview_h);
    if pixels > limits.max_pixels || preview_pixels > limits.max_pixels {
        return Err(budget("View or annotated preview exceeds max_pixels."));
    }
    let original_bytes = pixels
        .checked_mul(4)
        .ok_or_else(|| budget("Highlight size overflow."))?;
    let preview_bytes = preview_pixels
        .checked_mul(4)
        .ok_or_else(|| budget("Highlight size overflow."))?;
    let working = original_bytes
        .checked_add(preview_bytes)
        .and_then(|n| n.checked_add(view.face_table.len() as u64))
        .ok_or_else(|| budget("Highlight working size overflow."))?;
    if working > limits.max_working_bytes {
        return Err(budget(
            "Highlight working buffers exceed max_working_bytes.",
        ));
    }

    // One flag per saved face-table entry: 0 unselected, 1 selected, 2 selected and seen.
    let mut flags = zeroed(view.face_table.len() as u64)?;
    for (i, face) in view.face_table.iter().enumerate() {
        if i % CHECK_EVERY == 0 {
            clock.check()?;
        }
        if selection.contains(*face) {
            flags[i] = 1;
        }
    }

    let original = decode_original(original_png, w, h, original_bytes)?;
    clock.check()?;
    let mut rgba = zeroed(preview_bytes)?;
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.copy_from_slice(&BAND_COLOUR);
    }
    let (mut background, mut selected_visible, mut unselected_visible) = (0u64, 0u64, 0u64);
    let table = view.face_table.len() as u64;
    for i in 0..pixels as usize {
        if i % CHECK_EVERY == 0 {
            clock.check()?;
        }
        let id = view.face_ids[i];
        let depth = view.depth_mm[i];
        if u64::from(id) > table
            || !depth.is_finite()
            || (id == 0 && depth != 0.0)
            || (id != 0 && depth <= 0.0)
        {
            return Err(invalid(
                "buffers",
                format!(
                    "Saved ID/depth is inconsistent at pixel [{},{}].",
                    i % w as usize,
                    i / w as usize
                ),
            ));
        }
        let source = &original[i * 4..i * 4 + 4];
        let (x, y) = (
            (i % w as usize) as u64,
            (i / w as usize) as u64 + u64::from(BAND),
        );
        let offset = ((y * u64::from(preview_w) + x) * 4) as usize;
        let target = &mut rgba[offset..offset + 4];
        if id == 0 {
            background += 1;
            target.copy_from_slice(source);
        } else if flags[id as usize - 1] != 0 {
            flags[id as usize - 1] = 2;
            selected_visible += 1;
            for c in 0..3 {
                target[c] = tint_channel(source[c], TINT[c]);
            }
            target[3] = 255;
        } else {
            unselected_visible += 1;
            target.copy_from_slice(source);
        }
    }
    drop(original);
    let selected_in_table = flags.iter().filter(|&&f| f != 0).count() as u64;
    let selected_faces_visible = flags.iter().filter(|&&f| f == 2).count() as u64;
    drop(flags);

    let membership = selection.membership_sha256();
    let lines = [
        "SELECTION HIGHLIGHT / VISIBLE SAVED IDS".to_owned(),
        format!("MEMBERSHIP {}", membership[..16].to_ascii_uppercase()),
        "WHOLE FACES MAY EXCEED VIEW".to_owned(),
        "REVIEW IMAGE / NOT PICKABLE".to_owned(),
    ];
    for (i, line) in lines.iter().enumerate() {
        super::comparison::text(&mut rgba, preview_w, 4, 3 + i as u32 * 15, line);
    }
    clock.check()?;

    let mut sink = Capped {
        out: Vec::new(),
        limit: limits.max_output_bytes,
        failed: false,
    };
    {
        use image::ImageEncoder;
        image::codecs::png::PngEncoder::new(&mut sink)
            .write_image(&rgba, preview_w, preview_h, image::ExtendedColorType::Rgba8)
            .map_err(|e| {
                if e.to_string().contains("highlight_output_budget_exceeded") {
                    budget("Highlight PNG exceeds max_output_bytes.")
                } else {
                    invalid("highlight", format!("Highlight PNG encoding failed: {e}"))
                }
            })?;
    }
    // The encoder has been dropped here, so a trailer error it swallowed is visible as `failed`.
    if sink.failed {
        return Err(budget(
            "Highlight PNG exceeds max_output_bytes (a trailer write was refused).",
        ));
    }
    if !sink.out.ends_with(&IEND_CHUNK) {
        return Err(invalid(
            "highlight",
            "Encoded highlight PNG is missing its complete IEND trailer.",
        ));
    }
    drop(rgba);
    clock.check()?;
    let png = sink.out;
    // Top-level model / membership_sha256 / original_image_sha256 are what the selection store
    // checks before binding this PNG; the caller adds observation-manifest/view references.
    let metadata = json!({
        "kind": "selection_highlight_review_image",
        "scope": "review image of visible saved IDs; not pickable; whole selected faces may extend beyond or be hidden in this view; hidden and rear selected faces are not revealed",
        "pickable": false,
        "model": view.model,
        "membership_sha256": membership,
        "selection_faces": selection.len(),
        "original_image_sha256": view.image_sha256,
        "camera": view.camera,
        "mode": view.mode,
        "view_implementation_sha256": view.implementation_sha256,
        "pixels": {"total": pixels, "background": background, "foreground": pixels - background,
                   "selected_visible": selected_visible, "unselected_visible": unselected_visible},
        "faces": {"selected_in_view_table": selected_in_table, "selected_faces_visible": selected_faces_visible,
                  "selected_faces_not_visible_in_view": (selection.len() as u64).saturating_sub(selected_faces_visible)},
        "overlay": {"rule": "selected visible: (2*original + 3*tint + 2) / 5 per RGB, alpha 255; all other data pixels byte-identical",
                    "tint_rgb": TINT},
        "display": {"width": preview_w, "height": preview_h, "band": BAND,
                    "data_rect": [0, BAND, w, h], "band_colour": BAND_COLOUR},
        "png_sha256": crate::evidence::digest_bytes(&png),
    });
    Ok(SelectionHighlight { png, metadata })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modeller::camera::Projection;
    use crate::modeller::mesh::{IDENTITY, Mesh, ModelAsset, ModelObject};
    use image::ImageEncoder;

    const W: u32 = 4;
    const H: u32 = 2;
    /// face_table[id-1]: (0,0,0) (0,0,1) (1,0,5) (1,0,4); (1,0,4) never appears in the IDs (rear).
    const TABLE: [(usize, usize, usize); 4] = [(0, 0, 0), (0, 0, 1), (1, 0, 5), (1, 0, 4)];
    /// Row 0: 1 2 0 3 ; row 1: 2 1 0 0
    const IDS: [u32; 8] = [1, 2, 0, 3, 2, 1, 0, 0];

    fn binding() -> ModelBinding {
        ModelBinding {
            document_id: "highlight-test".into(),
            revision: "r0001".into(),
            revision_sha256: "a".repeat(64),
        }
    }

    /// Literal original colours: background alpha 0, foreground opaque, all pixels distinct.
    fn original_rgba() -> Vec<u8> {
        IDS.iter()
            .enumerate()
            .flat_map(|(i, &id)| {
                let i = i as u8;
                [
                    10 + 20 * i,
                    200 - 15 * i,
                    30 + 7 * i,
                    if id == 0 { 0 } else { 255 },
                ]
            })
            .collect()
    }

    fn encode(rgba: &[u8], w: u32, h: u32, colour: image::ExtendedColorType) -> Vec<u8> {
        let mut out = Vec::new();
        image::codecs::png::PngEncoder::new(&mut out)
            .write_image(rgba, w, h, colour)
            .unwrap();
        out
    }

    fn view(png: &[u8]) -> VerifiedView {
        VerifiedView {
            camera: Camera {
                eye_mm: [0.0, 0.0, 30.0],
                target_mm: [0.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                projection: Projection::Orthographic { width_mm: 4.0 },
                near_mm: 1.0,
                far_mm: 100.0,
                width: W,
                height: H,
                clip_planes: vec![],
            },
            model: binding(),
            implementation_sha256: "b".repeat(64),
            image_sha256: crate::evidence::digest_bytes(png),
            mode: "neutral".into(),
            face_ids: IDS.to_vec(),
            depth_mm: IDS
                .iter()
                .map(|&i| if i == 0 { 0.0 } else { 10.0 + i as f32 })
                .collect(),
            face_table: TABLE
                .iter()
                .map(|&(object, mesh, face)| FaceRef { object, mesh, face })
                .collect(),
        }
    }

    /// Two objects placing one 6-face mesh, so every TABLE entry is a valid current FaceRef.
    fn asset() -> ModelAsset {
        let positions = (0..8)
            .map(|i| [i as f64, (i * i) as f64, 0.5 * i as f64])
            .collect();
        let triangles = (0..6).map(|t| [t, t + 1, t + 2]).collect();
        let object = |id: &str| ModelObject {
            id: id.into(),
            name: id.into(),
            mesh: 0,
            transform: IDENTITY,
        };
        ModelAsset {
            meshes: vec![Mesh {
                id: "m".into(),
                positions,
                triangles,
                corner_normals: None,
                corner_uv0: None,
                corner_colours: None,
                face_materials: vec![None; 6],
            }],
            objects: vec![object("a"), object("b")],
            materials: vec![],
            textures: vec![],
            source_to_mm_z_up: IDENTITY,
            normalization: IDENTITY,
            diagnostics: vec![],
        }
    }

    fn set(faces: &[(usize, usize, usize)]) -> FaceSet {
        FaceSet::from_faces(
            &asset(),
            faces
                .iter()
                .map(|&(object, mesh, face)| FaceRef { object, mesh, face }),
        )
        .unwrap()
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        (img.width(), img.height(), img.into_raw())
    }

    fn data_pixel(decoded: &(u32, u32, Vec<u8>), i: usize) -> [u8; 4] {
        let (x, y) = (i % W as usize, i / W as usize + BAND as usize);
        let o = (y * decoded.0 as usize + x) * 4;
        decoded.2[o..o + 4].try_into().unwrap()
    }

    fn code(r: ModelResult<SelectionHighlight>) -> (String, Option<String>, i32) {
        let e = match r {
            Err(e) => e,
            Ok(image) => panic!(
                "expected a typed refusal, got {} PNG bytes",
                image.png.len()
            ),
        };
        (e.code, e.field, e.exit_code)
    }

    #[test]
    fn selected_visible_pixels_are_tinted_and_every_other_data_byte_is_unchanged() {
        let original = original_rgba();
        let png = encode(&original, W, H, image::ExtendedColorType::Rgba8);
        let v = view(&png);
        // Select face (0,0,1) [id 2] and the rear face (1,0,4) [id 4, never visible].
        let selection = set(&[(0, 0, 1), (1, 0, 4)]);
        let out = render_selection_highlight(
            &v,
            &selection,
            &binding(),
            &png,
            &HighlightLimits::default(),
        )
        .unwrap();
        let decoded = decode(&out.png);
        assert_eq!((decoded.0, decoded.1), (MIN_PREVIEW_WIDTH, H + BAND));
        for (i, &id) in IDS.iter().enumerate() {
            let src: [u8; 4] = original[i * 4..i * 4 + 4].try_into().unwrap();
            let want = if id == 2 {
                [
                    tint_channel(src[0], TINT[0]),
                    tint_channel(src[1], TINT[1]),
                    tint_channel(src[2], TINT[2]),
                    255,
                ]
            } else {
                src // unselected foreground, background (alpha 0) and the occluder of the rear face
            };
            assert_eq!(data_pixel(&decoded, i), want, "pixel {i} id {id}");
        }
        // Right filler beside the 4-px-wide data and the band are the band colour where no text is drawn.
        let filler = ((BAND as usize) * decoded.0 as usize + 300) * 4;
        assert_eq!(&decoded.2[filler..filler + 4], &BAND_COLOUR);
        assert_eq!(&decoded.2[0..4], &BAND_COLOUR);
        // Some legend text pixels exist in the band and none in the data rectangle.
        let band_white = decoded.2[..(BAND as usize * decoded.0 as usize * 4)]
            .chunks_exact(4)
            .filter(|p| *p == [255, 255, 255, 255])
            .count();
        assert!(band_white > 100, "legend text missing");

        let m = &out.metadata;
        assert_eq!(m["pickable"], false);
        assert_eq!(m["model"], serde_json::to_value(binding()).unwrap());
        // The fields the selection store checks before binding the PNG.
        assert_eq!(
            serde_json::from_value::<ModelBinding>(m["model"].clone()).unwrap(),
            binding()
        );
        assert_eq!(m["membership_sha256"], selection.membership_sha256());
        assert_eq!(
            m["original_image_sha256"],
            crate::evidence::digest_bytes(&png)
        );
        assert_eq!(m["selection_faces"], 2);
        assert_eq!(m["mode"], "neutral");
        assert_eq!(m["camera"], serde_json::to_value(&v.camera).unwrap());
        assert_eq!(m["view_implementation_sha256"], "b".repeat(64));
        assert_eq!(
            m["pixels"],
            json!({"total": 8, "background": 3, "foreground": 5,
                                        "selected_visible": 2, "unselected_visible": 3})
        );
        assert_eq!(
            m["faces"],
            json!({"selected_in_view_table": 2, "selected_faces_visible": 1,
                                       "selected_faces_not_visible_in_view": 1})
        );
        assert_eq!(m["display"]["data_rect"], json!([0, BAND, W, H]));
        assert_eq!(m["png_sha256"], crate::evidence::digest_bytes(&out.png));
    }

    #[test]
    fn front_face_selection_tints_only_its_own_pixels_and_empty_selection_changes_nothing() {
        let original = original_rgba();
        let png = encode(&original, W, H, image::ExtendedColorType::Rgba8);
        let v = view(&png);
        let out = render_selection_highlight(
            &v,
            &set(&[(0, 0, 0), (1, 0, 5)]),
            &binding(),
            &png,
            &HighlightLimits::default(),
        )
        .unwrap();
        let decoded = decode(&out.png);
        let tinted: Vec<usize> = (0..8)
            .filter(|&i| {
                data_pixel(&decoded, i) != <[u8; 4]>::try_from(&original[i * 4..i * 4 + 4]).unwrap()
            })
            .collect();
        assert_eq!(tinted, vec![0, 3, 5], "ids 1 and 3 only");

        let empty = FaceSet::from_faces(&asset(), std::iter::empty()).unwrap();
        let out =
            render_selection_highlight(&v, &empty, &binding(), &png, &HighlightLimits::default())
                .unwrap();
        let decoded = decode(&out.png);
        for i in 0..8 {
            assert_eq!(&data_pixel(&decoded, i)[..], &original[i * 4..i * 4 + 4]);
        }
        assert_eq!(out.metadata["pixels"]["selected_visible"], 0);
    }

    #[test]
    fn stale_or_mismatched_png_and_binding_are_refused() {
        let original = original_rgba();
        let png = encode(&original, W, H, image::ExtendedColorType::Rgba8);
        let v = view(&png);
        let s = set(&[(0, 0, 1)]);
        let other = ModelBinding {
            revision: "r0002".into(),
            ..binding()
        };
        assert_eq!(
            code(render_selection_highlight(
                &v,
                &s,
                &other,
                &png,
                &HighlightLimits::default()
            )),
            ("observation_conflict".into(), Some("model".into()), 5)
        );
        let mut changed = original.clone();
        changed[0] ^= 1;
        let stale = encode(&changed, W, H, image::ExtendedColorType::Rgba8);
        assert_eq!(
            code(render_selection_highlight(
                &v,
                &s,
                &binding(),
                &stale,
                &HighlightLimits::default()
            )),
            ("observation_conflict".into(), Some("image".into()), 5)
        );
        // A PNG whose hash is bound but whose content is the wrong size or colour type.
        for bad in [
            encode(&original[..24], 3, 2, image::ExtendedColorType::Rgba8),
            encode(
                &original
                    .chunks_exact(4)
                    .flat_map(|p| [p[0], p[1], p[2]])
                    .collect::<Vec<_>>(),
                W,
                H,
                image::ExtendedColorType::Rgb8,
            ),
            b"not a png".to_vec(),
        ] {
            let bound = view(&bad);
            let (c, f, x) = code(render_selection_highlight(
                &bound,
                &s,
                &binding(),
                &bad,
                &HighlightLimits::default(),
            ));
            assert_eq!(
                (c.as_str(), f.as_deref(), x),
                ("invalid_observation", Some("image"), 2)
            );
        }
    }

    #[test]
    fn inconsistent_saved_buffers_are_refused() {
        let png = encode(&original_rgba(), W, H, image::ExtendedColorType::Rgba8);
        let s = set(&[(0, 0, 1)]);
        let cases: Vec<Box<dyn Fn(&mut VerifiedView)>> = vec![
            Box::new(|v| v.face_ids[0] = 5),   // beyond the 4-entry table
            Box::new(|v| v.depth_mm[2] = 1.0), // background with depth
            Box::new(|v| v.depth_mm[0] = 0.0), // face without depth
            Box::new(|v| v.depth_mm[0] = f32::NAN),
            Box::new(|v| {
                v.face_ids.pop();
            }), // wrong length
            Box::new(|v| {
                v.depth_mm.push(0.0);
            }),
        ];
        for (i, edit) in cases.iter().enumerate() {
            let mut v = view(&png);
            edit(&mut v);
            let (c, f, _) = code(render_selection_highlight(
                &v,
                &s,
                &binding(),
                &png,
                &HighlightLimits::default(),
            ));
            assert_eq!(
                (c.as_str(), f.as_deref()),
                ("invalid_observation", Some("buffers")),
                "case {i}"
            );
        }
    }

    #[test]
    fn budgets_and_cancellation_refuse_without_output() {
        let png = encode(&original_rgba(), W, H, image::ExtendedColorType::Rgba8);
        let v = view(&png);
        let s = set(&[(0, 0, 1)]);
        let preview = u64::from(MIN_PREVIEW_WIDTH) * u64::from(H + BAND);
        let with = |f: &dyn Fn(&mut HighlightLimits)| {
            let mut l = HighlightLimits::default();
            f(&mut l);
            l
        };
        for (what, limits) in [
            ("data/preview pixels", with(&|l| l.max_pixels = preview - 1)),
            (
                "encoded input",
                with(&|l| l.max_png_bytes = png.len() as u64 - 1),
            ),
            (
                "working",
                with(&|l| l.max_working_bytes = 8 * 4 + preview * 4 + 4 - 1),
            ),
            ("encoded output", with(&|l| l.max_output_bytes = 64)),
        ] {
            let (c, _, x) = code(render_selection_highlight(
                &v,
                &s,
                &binding(),
                &png,
                &limits,
            ));
            assert_eq!(
                (c.as_str(), x),
                ("observation_budget_exceeded", 1),
                "{what}"
            );
        }
        // The exact working budget is sufficient: the boundary is not off by one.
        let exact = with(&|l| l.max_working_bytes = 8 * 4 + preview * 4 + 4);
        render_selection_highlight(&v, &s, &binding(), &png, &exact).unwrap();
        let cancelled = HighlightLimits {
            cancellation: Some(Arc::new(AtomicBool::new(true))),
            ..HighlightLimits::default()
        };
        let (c, f, x) = code(render_selection_highlight(
            &v,
            &s,
            &binding(),
            &png,
            &cancelled,
        ));
        assert_eq!(
            (c.as_str(), f.as_deref(), x),
            ("observation_cancelled", Some("cancellation"), 130)
        );
        assert!(serde_json::from_value::<HighlightLimits>(json!({"max_pixel": 1})).is_err());
    }

    #[test]
    fn output_sink_capacity_never_exceeds_a_non_power_of_two_cap() {
        const CAP: u64 = 10_000;
        // Small 7-byte chunks cross every growth step; 10_000 is not a multiple of 7.
        let mut sink = Capped {
            out: Vec::new(),
            limit: CAP,
            failed: false,
        };
        let chunk = [0xA5u8; 7];
        let mut written = 0u64;
        loop {
            match sink.write(&chunk) {
                Ok(n) => {
                    written += n as u64;
                    assert!(
                        sink.out.capacity() as u64 <= CAP,
                        "capacity {} after {written} B",
                        sink.out.capacity()
                    );
                }
                Err(e) => {
                    assert_eq!(e.to_string(), "highlight_output_budget_exceeded");
                    break;
                }
            }
        }
        assert_eq!(
            written,
            CAP / 7 * 7,
            "refused only when the next chunk would cross the cap"
        );
        assert_eq!(
            sink.out.len() as u64,
            written,
            "a refused write appends nothing"
        );
        assert!(
            sink.out.capacity() as u64 <= CAP,
            "capacity {} after refusal",
            sink.out.capacity()
        );
        assert!(sink.out.iter().all(|&b| b == 0xA5));

        // Exactly filling the cap succeeds with capacity bounded by it; one more byte is refused.
        let mut exact = Capped {
            out: Vec::new(),
            limit: CAP,
            failed: false,
        };
        for _ in 0..625 {
            exact.write(&[1u8; 16]).unwrap();
        }
        assert_eq!(exact.out.len() as u64, CAP);
        assert!(exact.out.capacity() as u64 <= CAP);
        assert!(exact.write(&[1]).is_err());
        assert!(exact.out.capacity() as u64 <= CAP);
    }

    #[test]
    fn encoded_highlight_capacity_stays_within_max_output_bytes() {
        let png = encode(&original_rgba(), W, H, image::ExtendedColorType::Rgba8);
        let v = view(&png);
        let s = set(&[(0, 0, 1)]);
        let natural =
            render_selection_highlight(&v, &s, &binding(), &png, &HighlightLimits::default())
                .unwrap()
                .png
                .len() as u64;
        // A non-power-of-two cap just above the real encoded size: success, bounded retention,
        // and byte-identical output to the unconstrained encoding.
        let cap = natural + 3;
        let limits = HighlightLimits {
            max_output_bytes: cap,
            ..HighlightLimits::default()
        };
        let out = render_selection_highlight(&v, &s, &binding(), &png, &limits).unwrap();
        assert_eq!(out.png.len() as u64, natural);
        assert!(
            out.png.capacity() as u64 <= cap,
            "capacity {} > cap {cap}",
            out.png.capacity()
        );
        // One byte short of the real size is refused with the budget code.
        let short = HighlightLimits {
            max_output_bytes: natural - 1,
            ..HighlightLimits::default()
        };
        let (c, _, x) = code(render_selection_highlight(&v, &s, &binding(), &png, &short));
        assert_eq!((c.as_str(), x), ("observation_budget_exceeded", 1));
    }

    #[test]
    fn a_refused_write_is_sticky_even_if_a_later_small_write_would_fit() {
        let mut sink = Capped {
            out: Vec::new(),
            limit: 10,
            failed: false,
        };
        sink.write_all(&[1u8; 8]).unwrap();
        assert!(sink.write(&[2u8; 4]).is_err(), "8 + 4 > 10 is refused");
        assert!(sink.failed);
        // Two more bytes would fit, but a PNG with a missing chunk tail is never success.
        assert!(sink.write(&[3u8; 2]).is_err());
        assert_eq!(
            sink.out,
            vec![1u8; 8],
            "nothing appended after the first refusal"
        );
    }

    #[test]
    fn every_cap_inside_the_iend_trailer_is_refused_and_every_success_is_complete() {
        let png = encode(&original_rgba(), W, H, image::ExtendedColorType::Rgba8);
        let v = view(&png);
        let s = set(&[(0, 0, 1)]);
        let full =
            render_selection_highlight(&v, &s, &binding(), &png, &HighlightLimits::default())
                .unwrap()
                .png;
        assert!(
            full.ends_with(&IEND_CHUNK),
            "unconstrained output ends with the exact IEND chunk"
        );
        let natural = full.len() as u64;
        // natural-12 ..= natural-1 truncates inside the 12-byte IEND chunk (length, type, CRC):
        // the writes png 0.18.1 performs from Drop, whose error it discards.
        for cap in natural - 12..natural {
            let limits = HighlightLimits {
                max_output_bytes: cap,
                ..HighlightLimits::default()
            };
            let (c, _, x) = code(render_selection_highlight(
                &v,
                &s,
                &binding(),
                &png,
                &limits,
            ));
            assert_eq!(
                (c.as_str(), x),
                ("observation_budget_exceeded", 1),
                "cap {cap} of {natural}"
            );
        }
        for cap in [natural, natural + 1, natural + 3] {
            let limits = HighlightLimits {
                max_output_bytes: cap,
                ..HighlightLimits::default()
            };
            let out = render_selection_highlight(&v, &s, &binding(), &png, &limits).unwrap();
            assert!(
                out.png == full,
                "cap {cap}: output differs from the unconstrained encoding"
            );
            assert!(out.png.ends_with(&IEND_CHUNK));
            assert_eq!(
                out.metadata["png_sha256"],
                crate::evidence::digest_bytes(&out.png)
            );
            image::load_from_memory_with_format(&out.png, image::ImageFormat::Png).unwrap();
        }
    }
}
