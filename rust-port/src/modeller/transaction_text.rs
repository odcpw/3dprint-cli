//! FM12 exact attached text: raised (emboss) or recessed (engrave) lettering on one whole
//! identity-placed object, built in the declared Blender adapter and re-verified natively.
//!
//! Native, before Blender starts:
//! - the font file must match its declared sha256 (exit 5 otherwise); its TrueType outlines
//!   are read natively (`text/font.rs`), laid out by advance widths and flattened;
//! - the footprint (NonZero union of the glyph contours in the text plane) must print as
//!   strokes: its morphological stroke and gap widths are measured against the Q2 line width;
//! - no protected face may lie within `clearance_mm` of the operand solid (exit 2);
//! - a ray along -n through every footprint sample must meet the target surface within
//!   `max_surface_deviation_mm` of the text plane, unobstructed, on `onto_feature` when one is
//!   named (not attached: exit 1); an engraving must leave `min_wall_mm` under its floor.
//!
//! Blender (pinned `adapter_text_relief`, whole mode) extrudes the same footprint into a
//! closed solid, unions or subtracts it with the Exact Boolean, and also measures every glyph
//! with its own FreeType reader. Native, after: the whole-mode stitch keeps every protected
//! face bit-exact; the FreeType glyph areas must match the native ones; the enclosed volume
//! must change by the footprint area times the probed relief; the generated glyph tops (or
//! groove floors) must cover the footprint area; the shell count may not grow; then the
//! transaction runs all eight FM04 checks. Changed and new faces are adapter-generated.
use super::super::adapters::blender::{AdapterBudget, AdapterMode, Attachment, BlenderCandidate, BlenderParams};
use super::super::mesh::{IDENTITY, Mesh, ModelAsset, ModelError, ModelResult};
use super::super::operations::{FaceOrigin, Work};
use super::super::select::FaceSet;
use super::super::spatial::FaceRef;
use super::super::text::font::Font;
use super::super::text::probe::{Frame, Probe, cross, dot, norm};
use super::super::text::shape::{Footprint, mm};
use super::error;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

pub const TEXT_SCRIPT: &str = "adapter_text_relief";
pub const TEXT_SCHEMA: &str = "3dp/model-text-relief/1";
pub const PROFILE_SCHEMA: &str = "3dp/model-text-profile/1";
pub const DEFAULT_PROFILE: &str = include_str!("text/text-profile.toml");

// ------------------------------------------------------------------ profile

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextProfile {
    pub schema: String,
    pub legibility: Legibility,
    pub outline: OutlineProfile,
    pub attachment: AttachmentProfile,
    pub verification: VerificationProfile,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Legibility {
    pub line_width_mm: f64,
    pub max_changed_area_fraction: f64,
    pub width_resolution_mm: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutlineProfile {
    pub flatten_tolerance_mm: f64,
    pub arc_tolerance_mm: f64,
    pub max_characters: usize,
    pub min_cap_height_mm: f64,
    pub max_cap_height_mm: f64,
    pub max_depth_mm: f64,
    pub max_font_bytes: u64,
    pub max_footprint_vertices: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachmentProfile {
    pub overlap_mm: f64,
    pub min_embed_mm: f64,
    pub max_surface_deviation_mm: f64,
    pub sample_spacing_mm: f64,
    pub max_samples: usize,
    pub search_mm: f64,
    pub clearance_mm: f64,
    pub min_wall_mm: f64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationProfile {
    pub volume_tolerance_fraction: f64,
    pub cap_area_tolerance_fraction: f64,
    pub cap_normal_tolerance_deg: f64,
    pub cap_plane_tolerance_mm: f64,
    pub glyph_area_tolerance_fraction: f64,
}

pub fn profile() -> TextProfile {
    let profile: TextProfile = toml::from_str(DEFAULT_PROFILE).expect("embedded text profile parses");
    assert_eq!(profile.schema, PROFILE_SCHEMA);
    profile
}

fn profile_sha256() -> String {
    crate::evidence::hex_lower(&Sha256::digest(DEFAULT_PROFILE.as_bytes()))
}

// ------------------------------------------------------------------ request

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FontRef {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextMode {
    /// Raised lettering, unioned onto the surface.
    Emboss,
    /// Recessed lettering, subtracted from the surface.
    Engrave,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    /// The text plane's origin: the middle of the cap height, centred on the ink.
    pub anchor_mm: [f64; 3],
    /// Outward surface normal (the reader looks along -normal).
    pub normal: [f64; 3],
    /// Up direction of the letters; projected off the normal.
    pub up: [f64; 3],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineWidth {
    pub mm: f64,
    /// Where the value comes from (for example a hash-bound slicer process).
    pub source: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextParams {
    pub text: String,
    pub font: FontRef,
    pub mode: TextMode,
    pub cap_height_mm: f64,
    /// Relief height above the surface (emboss) or groove depth below it (engrave).
    pub depth_mm: f64,
    pub placement: Placement,
    /// The footprint must lie on faces of this named feature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onto_feature: Option<String>,
    #[serde(default)]
    pub letter_spacing_mm: f64,
    pub min_stroke_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_gap_mm: Option<f64>,
    /// Engrave: material left under the groove floor; profile default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_wall_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_surface_deviation_mm: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_mm: Option<f64>,
    /// The Q2 line width the strokes are measured against; profile default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_width: Option<LineWidth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<AdapterBudget>,
}

fn refuse(code: &str, field: &str, message: impl Into<String>, exit: i32) -> ModelError {
    error(code, field, message, exit)
}
fn invalid(field: &str, message: impl Into<String>) -> ModelError {
    refuse("edit_text_invalid", field, message, 2)
}

// ------------------------------------------------------------------ plan

#[derive(Clone, Debug, Serialize)]
pub struct GlyphRecord {
    pub character: String,
    pub codepoint: String,
    pub glyph: u16,
    pub advance_units: u16,
    /// NonZero area of the glyph outline in font units squared (fine flattening).
    pub area_units2: f64,
    pub origin_u_mm: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct FontIdentity {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    pub full_name: Option<String>,
    pub units_per_em: u16,
    pub cap_height_units: f64,
    pub cap_height_source: &'static str,
    pub bbox_height_units: i32,
    pub reader: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub struct Legible {
    pub line_width_mm: f64,
    pub line_width_source: Value,
    pub min_stroke_mm: f64,
    pub min_gap_mm: f64,
    pub measured_stroke_mm: f64,
    pub measured_stroke_saturated: bool,
    pub measured_gap_mm: f64,
    pub measured_gap_saturated: bool,
    pub changed_area_fraction_limit: f64,
    /// Fraction of each character's area lost by an opening at min_stroke_mm.
    pub thin_fraction_by_character: Vec<(String, f64)>,
    pub rule: &'static str,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct AttachmentReport {
    pub samples: u64,
    pub grid_samples: u64,
    pub boundary_samples: u64,
    pub attached: u64,
    pub no_surface: u64,
    pub floating: u64,
    pub surface_above: u64,
    pub obstructed: u64,
    pub off_feature: u64,
    pub max_gap_below_mm: f64,
    pub surface_t_min_mm: f64,
    pub surface_t_max_mm: f64,
    pub first_failure: Option<Value>,
    pub min_remaining_wall_mm: Option<f64>,
    pub min_remaining_wall_at_mm: Option<[f64; 3]>,
    pub bucketed_faces: u64,
    pub mean_relief_mm: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TextPlan {
    pub schema: &'static str,
    pub text: String,
    pub mode: TextMode,
    pub font: FontIdentity,
    pub object: usize,
    pub frame: Frame,
    pub cap_height_mm: f64,
    pub depth_mm: f64,
    pub overlap_mm: f64,
    pub max_surface_deviation_mm: f64,
    pub letter_spacing_mm: f64,
    pub scale_mm_per_unit: f64,
    pub operand_t_mm: [f64; 2],
    pub glyphs: Vec<GlyphRecord>,
    pub footprint_area_mm2: f64,
    pub footprint_paths: usize,
    pub footprint_vertices: usize,
    pub footprint_bounds_mm: [[f64; 2]; 2],
    pub footprint_sha256: String,
    pub legibility: Legible,
    pub protected_clearance_mm: f64,
    pub protected_faces_examined: u64,
    pub attachment: AttachmentReport,
    pub expected_volume_change_mm3: f64,
    pub profile_sha256: String,
    pub rule: &'static str,
}

fn validate(params: &TextParams, p: &TextProfile) -> ModelResult<()> {
    let chars: Vec<char> = params.text.chars().collect();
    if chars.is_empty() || chars.len() > p.outline.max_characters || params.text.trim().is_empty() {
        return Err(invalid(
            "parameters.text",
            format!("text must be 1..={} visible characters on one line", p.outline.max_characters),
        ));
    }
    if let Some(c) = chars.iter().find(|c| c.is_control()) {
        return Err(invalid("parameters.text", format!("control character U+{:04X} is not allowed", *c as u32)));
    }
    let pos = |v: f64| v.is_finite() && v > 0.0;
    if !(pos(params.cap_height_mm)
        && (p.outline.min_cap_height_mm..=p.outline.max_cap_height_mm).contains(&params.cap_height_mm))
    {
        return Err(invalid(
            "parameters.cap_height_mm",
            format!("cap_height_mm must be {}..={} mm", p.outline.min_cap_height_mm, p.outline.max_cap_height_mm),
        ));
    }
    if !(pos(params.depth_mm) && params.depth_mm <= p.outline.max_depth_mm) {
        return Err(invalid("parameters.depth_mm", format!("depth_mm must be in (0, {}] mm", p.outline.max_depth_mm)));
    }
    if !(params.letter_spacing_mm.is_finite() && params.letter_spacing_mm.abs() <= params.cap_height_mm) {
        return Err(invalid("parameters.letter_spacing_mm", "letter_spacing_mm must be finite and at most the cap height in size"));
    }
    if !pos(params.min_stroke_mm) || params.min_gap_mm.is_some_and(|g| !pos(g)) {
        return Err(invalid("parameters.min_stroke_mm", "min_stroke_mm (and min_gap_mm) must be positive"));
    }
    if params.min_wall_mm.is_some_and(|w| !pos(w)) {
        return Err(invalid("parameters.min_wall_mm", "min_wall_mm must be positive"));
    }
    if params.line_width.as_ref().is_some_and(|l| !pos(l.mm)) {
        return Err(invalid("parameters.line_width.mm", "line width must be positive"));
    }
    let dev = params.max_surface_deviation_mm.unwrap_or(p.attachment.max_surface_deviation_mm);
    let overlap = params.overlap_mm.unwrap_or(p.attachment.overlap_mm);
    if !(dev.is_finite() && dev >= 0.0) || !pos(overlap) {
        return Err(invalid("parameters.overlap_mm", "overlap_mm must be positive and max_surface_deviation_mm nonnegative"));
    }
    if overlap < dev + p.attachment.min_embed_mm {
        return Err(invalid(
            "parameters.overlap_mm",
            format!(
                "overlap_mm {overlap} must be at least max_surface_deviation_mm {dev} + min_embed_mm {}: the solid must reach past the surface everywhere",
                p.attachment.min_embed_mm
            ),
        ));
    }
    if params.mode == TextMode::Emboss && dev >= params.depth_mm {
        return Err(invalid("parameters.max_surface_deviation_mm", "the surface deviation must be smaller than the relief height"));
    }
    if params.mode == TextMode::Engrave && dev >= params.depth_mm {
        return Err(invalid("parameters.max_surface_deviation_mm", "the surface deviation must be smaller than the groove depth"));
    }
    let all = params.placement.anchor_mm.iter().chain(&params.placement.normal).chain(&params.placement.up);
    if all.clone().any(|v| !v.is_finite()) {
        return Err(invalid("parameters.placement", "placement values must be finite"));
    }
    if params.font.sha256.len() != 64 || !params.font.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
        return Err(invalid("parameters.font.sha256", "font.sha256 must be 64 lowercase hex digits"));
    }
    Ok(())
}

fn whole_object(parent: &ModelAsset, selected: &FaceSet) -> ModelResult<(usize, usize)> {
    let (Some(first), Some(last)) = (selected.faces().first(), selected.faces().last()) else {
        return Err(invalid("selection", "Empty selection"));
    };
    if first.object != last.object {
        return Err(invalid("selection", "Text changes exactly one object; select every face of that object"));
    }
    let object = parent.objects.get(first.object).ok_or_else(|| invalid("selection", "Selected object is absent"))?;
    let faces = parent.meshes[object.mesh].triangles.len();
    if selected.len() != faces {
        return Err(invalid(
            "selection",
            format!("Select every face of object {} ({faces}); the text region is placed by the request, not by the selection", first.object),
        ));
    }
    if object.transform != IDENTITY {
        return Err(invalid("selection", "Text requires an identity-placed object; place or bake its transform first"));
    }
    Ok((first.object, object.mesh))
}

struct Laid {
    footprint: Footprint,
    per_glyph: Vec<(String, Footprint)>,
    glyphs: Vec<GlyphRecord>,
    scale: f64,
}

fn read_font(params: &TextParams, p: &TextProfile) -> ModelResult<(Font, Vec<u8>, FontIdentity)> {
    let path = &params.font.path;
    let meta = std::fs::metadata(path).map_err(|e| {
        refuse("edit_text_font_unavailable", "parameters.font.path", format!("{}: {e}", path.display()), 2)
    })?;
    if meta.len() > p.outline.max_font_bytes {
        return Err(invalid("parameters.font.path", format!("font exceeds {} bytes", p.outline.max_font_bytes)));
    }
    let bytes = std::fs::read(path).map_err(|e| {
        refuse("edit_text_font_unavailable", "parameters.font.path", format!("{}: {e}", path.display()), 2)
    })?;
    let sha = crate::evidence::hex_lower(&Sha256::digest(&bytes));
    if sha != params.font.sha256 {
        let mut e = refuse(
            "edit_text_font_changed",
            "parameters.font.sha256",
            format!(
                "The font {} has sha256 {sha}, not the declared {}. Blender was not started.",
                path.display(),
                params.font.sha256
            ),
            5,
        );
        e.hint = "Re-read the font file you mean and declare its current sha256, or point to the exact font the text was designed with.".into();
        return Err(e);
    }
    let font = Font::parse(bytes.clone())
        .map_err(|e| refuse("edit_text_font_invalid", "parameters.font.path", format!("{}: {}", path.display(), e.0), 2))?;
    let identity = FontIdentity {
        path: path.display().to_string(),
        sha256: sha,
        bytes: bytes.len() as u64,
        full_name: font.full_name(),
        units_per_em: font.units_per_em,
        cap_height_units: font.cap_height_units,
        cap_height_source: font.cap_height_source,
        bbox_height_units: font.bbox_height_units,
        reader: "native TrueType glyf reader (rust-port/src/modeller/text/font.rs); advance widths, no kerning or shaping",
    };
    Ok((font, bytes, identity))
}

/// Lay one line out in the text plane: cap height scaled, anchored at the middle of the cap
/// height and the centre of the ink.
fn lay_out(font: &Font, params: &TextParams, p: &TextProfile) -> ModelResult<Laid> {
    let scale = params.cap_height_mm / font.cap_height_units;
    let tol_units = p.outline.flatten_tolerance_mm / scale;
    let mut pen = 0.0f64;
    let mut placed: Vec<(String, f64, Vec<Vec<[f64; 2]>>)> = Vec::new();
    let mut glyphs = Vec::new();
    for c in params.text.chars() {
        let id = font.glyph_id(c).ok_or_else(|| {
            refuse(
                "edit_text_glyph_missing",
                "parameters.text",
                format!("The font has no glyph for {c:?} (U+{:04X})", c as u32),
                2,
            )
        })?;
        let glyph = font
            .glyph(id, tol_units)
            .map_err(|e| refuse("edit_text_font_invalid", "parameters.font.path", e.0, 2))?;
        // Fine flattening for the FreeType cross-check area (font units).
        let fine = font
            .glyph(id, 0.05)
            .map_err(|e| refuse("edit_text_font_invalid", "parameters.font.path", e.0, 2))?;
        let fine_area = if fine.contours.is_empty() {
            0.0
        } else {
            Footprint::union(&fine.contours).area_mm2() // integer scale applies to both axes
        };
        let contours: Vec<Vec<[f64; 2]>> = glyph
            .contours
            .iter()
            .map(|c| c.iter().map(|q| [pen + q[0] * scale, q[1] * scale]).collect())
            .collect();
        glyphs.push(GlyphRecord {
            character: c.to_string(),
            codepoint: format!("U+{:04X}", c as u32),
            glyph: id,
            advance_units: glyph.advance,
            area_units2: fine_area,
            origin_u_mm: pen,
        });
        placed.push((c.to_string(), pen, contours));
        pen += f64::from(glyph.advance) * scale + params.letter_spacing_mm;
    }
    let all: Vec<Vec<[f64; 2]>> = placed.iter().flat_map(|g| g.2.iter().cloned()).collect();
    if all.is_empty() {
        return Err(invalid("parameters.text", "The text has no visible outline"));
    }
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for q in all.iter().flatten() {
        for k in 0..2 {
            lo[k] = lo[k].min(q[k]);
            hi[k] = hi[k].max(q[k]);
        }
    }
    let shift = [(lo[0] + hi[0]) / 2.0, params.cap_height_mm / 2.0];
    let moved = |cs: &[Vec<[f64; 2]>]| -> Vec<Vec<[f64; 2]>> {
        cs.iter().map(|c| c.iter().map(|q| [q[0] - shift[0], q[1] - shift[1]]).collect()).collect()
    };
    let footprint = Footprint::union(&moved(&all));
    let per_glyph = placed
        .iter()
        .filter(|g| !g.2.is_empty())
        .map(|g| (g.0.clone(), Footprint::union(&moved(&g.2))))
        .collect();
    for g in &mut glyphs {
        g.origin_u_mm -= shift[0];
    }
    if footprint.vertex_count() > p.outline.max_footprint_vertices {
        return Err(invalid(
            "parameters.text",
            format!("The footprint has {} vertices, over {}", footprint.vertex_count(), p.outline.max_footprint_vertices),
        ));
    }
    Ok(Laid {
        footprint,
        per_glyph,
        glyphs,
        scale,
    })
}

fn legibility(laid: &Laid, params: &TextParams, p: &TextProfile) -> ModelResult<Legible> {
    let (line, source) = match &params.line_width {
        Some(l) => (l.mm, l.source.clone()),
        None => (p.legibility.line_width_mm, json!({"profile":"text-profile.toml legibility.line_width_mm","sha256":profile_sha256()})),
    };
    let min_stroke = params.min_stroke_mm.max(line);
    let min_gap = params.min_gap_mm.unwrap_or(params.min_stroke_mm).max(line);
    let arc = p.outline.arc_tolerance_mm;
    let f = p.legibility.max_changed_area_fraction;
    let res = p.legibility.width_resolution_mm;
    let hi = params.cap_height_mm;
    let (stroke, stroke_sat) = laid.footprint.measured_width(false, f, hi, res, arc);
    let (gap, gap_sat) = laid.footprint.measured_width(true, f, hi, res, arc);
    let thin: Vec<(String, f64)> = laid
        .per_glyph
        .iter()
        .map(|(c, g)| {
            let a = g.area_mm2();
            (c.clone(), if a > 0.0 { g.opening_loss_mm2(min_stroke, arc) / a } else { 0.0 })
        })
        .collect();
    let report = Legible {
        line_width_mm: line,
        line_width_source: source,
        min_stroke_mm: min_stroke,
        min_gap_mm: min_gap,
        measured_stroke_mm: stroke,
        measured_stroke_saturated: stroke_sat,
        measured_gap_mm: gap,
        measured_gap_saturated: gap_sat,
        changed_area_fraction_limit: f,
        thin_fraction_by_character: thin.clone(),
        rule: "stroke = largest disk diameter whose opening removes at most the fraction of the footprint area; gap = largest whose closing fills at most that fraction; both must reach max(request, line width)",
    };
    if stroke < min_stroke {
        let worst = thin.iter().max_by(|a, b| a.1.total_cmp(&b.1)).cloned().unwrap_or_default();
        let mut e = refuse(
            "edit_text_stroke_too_thin",
            "parameters.cap_height_mm",
            format!(
                "Measured stroke width {stroke:.3} mm is below the minimum {min_stroke:.3} mm (line width {line} mm): at {:.2} mm cap height the strokes would not print as legible lines. Worst character {:?} loses {:.0}% of its area at {min_stroke:.3} mm. Blender was not started.",
                params.cap_height_mm,
                worst.0,
                worst.1 * 100.0
            ),
            1,
        );
        e.hint = "Use a larger cap_height_mm or a bolder font; the stroke width scales with the cap height.".into();
        return Err(e);
    }
    if gap < min_gap {
        let mut e = refuse(
            "edit_text_gap_too_narrow",
            "parameters.letter_spacing_mm",
            format!(
                "Measured gap between strokes {gap:.3} mm is below the minimum {min_gap:.3} mm (line width {line} mm): letters or counters would fuse. Blender was not started."
            ),
            1,
        );
        e.hint = "Increase letter_spacing_mm or cap_height_mm.".into();
        return Err(e);
    }
    Ok(report)
}

// ------------------------------------------------------------------ geometric pre-checks

/// Clip a triangle (frame coordinates) to t in [lo, hi].
fn clip_slab(tri: [[f64; 3]; 3], lo: f64, hi: f64) -> Vec<[f64; 3]> {
    let mut poly: Vec<[f64; 3]> = tri.to_vec();
    for (bound, keep_above) in [(lo, true), (hi, false)] {
        let inside = |p: &[f64; 3]| if keep_above { p[2] >= bound } else { p[2] <= bound };
        let mut out = Vec::with_capacity(poly.len() + 1);
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            let (ia, ib) = (inside(&a), inside(&b));
            if ia {
                out.push(a);
            }
            if ia != ib {
                let t = (bound - a[2]) / (b[2] - a[2]);
                out.push(std::array::from_fn(|k| a[k] + t * (b[k] - a[k])));
            }
        }
        poly = out;
        if poly.is_empty() {
            break;
        }
    }
    poly
}

fn segments_cross(a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]) -> bool {
    let o = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0]);
    let (d1, d2, d3, d4) = (o(c, d, a), o(c, d, b), o(a, b, c), o(a, b, d));
    ((d1 > 0.0) != (d2 > 0.0)) && ((d3 > 0.0) != (d4 > 0.0))
}

/// Whether a convex polygon (projected) meets the region.
fn polygon_meets(poly: &[[f64; 2]], region: &Footprint, edges: &[([f64; 2], [f64; 2])]) -> bool {
    if poly.iter().any(|&p| region.contains(p)) {
        return true;
    }
    let n = poly.len();
    let area: f64 = (0..n).map(|i| poly[i][0] * poly[(i + 1) % n][1] - poly[(i + 1) % n][0] * poly[i][1]).sum();
    let sign = area.signum();
    let inside = |q: [f64; 2]| {
        sign != 0.0
            && (0..n).all(|i| {
                let (a, b) = (poly[i], poly[(i + 1) % n]);
                sign * ((b[0] - a[0]) * (q[1] - a[1]) - (b[1] - a[1]) * (q[0] - a[0])) >= 0.0
            })
    };
    for &(a, b) in edges {
        if inside(a) {
            return true;
        }
        for i in 0..n {
            if segments_cross(poly[i], poly[(i + 1) % n], a, b) {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn protected_check(
    mesh: &Mesh,
    object: usize,
    mesh_index: usize,
    frame: &Frame,
    footprint: &Footprint,
    t: [f64; 2],
    clearance: f64,
    arc: f64,
    protected: &FaceSet,
    names: &[(String, &FaceSet)],
    work: &mut Work,
) -> ModelResult<u64> {
    let dilated = footprint.offset(clearance, arc);
    let Some([lo, hi]) = dilated.bounds() else {
        return Ok(0);
    };
    let edges: Vec<([f64; 2], [f64; 2])> = dilated
        .paths
        .iter()
        .flat_map(|path| (0..path.len()).map(move |i| (mm(&path[i]), mm(&path[(i + 1) % path.len()]))))
        .collect();
    let (t_lo, t_hi) = (t[0] - clearance, t[1] + clearance);
    let mut examined = 0u64;
    let mut hits: Vec<(usize, [f64; 3])> = Vec::new();
    for (k, f) in protected.faces().iter().enumerate() {
        if k % 4096 == 0 {
            work.step(4096)?;
        }
        if f.object != object || f.mesh != mesh_index {
            continue;
        }
        let q = mesh.triangles[f.face].map(|i| frame.to_frame(mesh.positions[i as usize]));
        let (mut a, mut b) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for p in &q {
            for j in 0..3 {
                a[j] = a[j].min(p[j]);
                b[j] = b[j].max(p[j]);
            }
        }
        if b[2] < t_lo || a[2] > t_hi || b[0] < lo[0] || a[0] > hi[0] || b[1] < lo[1] || a[1] > hi[1] {
            continue;
        }
        examined += 1;
        let clipped = clip_slab(q, t_lo, t_hi);
        if clipped.len() < 3 {
            continue;
        }
        let poly: Vec<[f64; 2]> = clipped.iter().map(|p| [p[0], p[1]]).collect();
        if polygon_meets(&poly, &dilated, &edges) {
            let c = clipped.iter().fold([0.0; 3], |s, p| [s[0] + p[0], s[1] + p[1], s[2] + p[2]]);
            let m = clipped.len() as f64;
            hits.push((f.face, frame.to_world([c[0] / m, c[1] / m, c[2] / m])));
        }
    }
    if let Some(&(face, at)) = hits.first() {
        let mut named: BTreeMap<String, u64> = BTreeMap::new();
        for (face, _) in &hits {
            let r = FaceRef { object, mesh: mesh_index, face: *face };
            for (name, set) in names {
                if set.contains(r) {
                    *named.entry(name.clone()).or_default() += 1;
                }
            }
        }
        let mut e = refuse(
            "edit_text_protected",
            "parameters.placement",
            format!(
                "The text solid comes within {clearance} mm of {} protected faces (features {:?}); first face {face} near ({:.3}, {:.3}, {:.3}) mm. Blender was not started.",
                hits.len(),
                named,
                at[0],
                at[1],
                at[2]
            ),
            2,
        );
        e.hint = "Move the anchor, shorten the text or reduce the cap height so the footprint stays clear of protected features.".into();
        return Err(e);
    }
    Ok(examined)
}

#[allow(clippy::too_many_arguments)]
fn probe_surface(
    mesh: &Mesh,
    object: usize,
    mesh_index: usize,
    frame: &Frame,
    footprint: &Footprint,
    params: &TextParams,
    t: [f64; 2],
    dev: f64,
    onto: Option<&FaceSet>,
    p: &TextProfile,
    work: &mut Work,
) -> ModelResult<AttachmentReport> {
    let a = &p.attachment;
    let Some([lo, hi]) = footprint.bounds() else {
        return Err(invalid("parameters.text", "empty footprint"));
    };
    let spacing = a.sample_spacing_mm;
    let nx = ((hi[0] - lo[0]) / spacing).ceil() as usize + 1;
    let ny = ((hi[1] - lo[1]) / spacing).ceil() as usize + 1;
    if nx.saturating_mul(ny) > a.max_samples.saturating_mul(4) {
        return Err(refuse(
            "edit_text_probe_too_large",
            "parameters.cap_height_mm",
            format!("The footprint needs {nx} x {ny} probe samples, over the profile's budget"),
            2,
        ));
    }
    // A fixed sub-micrometre offset keeps samples off exact mesh edges and vertices.
    const JITTER: [f64; 2] = [1.234_567e-7, 7.654_321e-8];
    let mut samples: Vec<([f64; 2], bool)> = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            let q = [lo[0] + (i as f64 + 0.5) * spacing, lo[1] + (j as f64 + 0.5) * spacing];
            if footprint.contains(q) {
                samples.push(([q[0] + JITTER[0], q[1] + JITTER[1]], true));
            }
        }
        work.step(nx as u64 * 8)?;
    }
    let grid = samples.len();
    for q in footprint.contours_mm().iter().flatten() {
        samples.push(([q[0] + JITTER[0], q[1] + JITTER[1]], false));
    }
    if samples.len() > a.max_samples {
        return Err(refuse(
            "edit_text_probe_too_large",
            "parameters.cap_height_mm",
            format!("{} probe samples exceed max_samples {}", samples.len(), a.max_samples),
            2,
        ));
    }
    let top = t[1] + a.clearance_mm;
    let window = [t[0] - dev - a.search_mm, top + a.search_mm];
    let cell = (4.0 * spacing).max(0.05);
    let probe = Probe::build(mesh, frame, [lo[0] - cell, lo[1] - cell], [hi[0] + cell, hi[1] + cell], window, cell, work)?;
    let mut report = AttachmentReport {
        samples: samples.len() as u64,
        grid_samples: grid as u64,
        boundary_samples: (samples.len() - grid) as u64,
        bucketed_faces: probe.bucketed_faces() as u64,
        surface_t_min_mm: f64::INFINITY,
        surface_t_max_mm: f64::NEG_INFINITY,
        ..AttachmentReport::default()
    };
    let mut relief_sum = 0.0;
    let mut relief_n = 0u64;
    let fail = |report: &mut AttachmentReport, kind: &str, q: [f64; 2], t_at: Option<f64>| {
        if report.first_failure.is_none() {
            let w = frame.to_world([q[0], q[1], t_at.unwrap_or(0.0)]);
            report.first_failure = Some(json!({"kind":kind,"text_plane_mm":q,"world_mm":w,"surface_t_mm":t_at}));
        }
    };
    let engrave = params.mode == TextMode::Engrave;
    for (k, &(q, on_grid)) in samples.iter().enumerate() {
        if k % 1024 == 0 {
            work.step(1024 * 32)?;
        }
        let all = probe.crossings(q[0], q[1]);
        let mut it = all.iter().filter(|c| c.t <= top);
        let Some(first) = it.next() else {
            report.no_surface += 1;
            fail(&mut report, "no_surface", q, None);
            continue;
        };
        if !first.entering {
            report.obstructed += 1;
            fail(&mut report, "obstructed", q, Some(first.t));
            continue;
        }
        let z = first.t;
        if z < -dev {
            report.floating += 1;
            report.max_gap_below_mm = report.max_gap_below_mm.max(-z);
            fail(&mut report, "floating", q, Some(z));
            continue;
        }
        if z > dev {
            report.surface_above += 1;
            fail(&mut report, "surface_above", q, Some(z));
            continue;
        }
        if let Some(set) = onto
            && !set.contains(FaceRef { object, mesh: mesh_index, face: first.face as usize })
        {
            report.off_feature += 1;
            fail(&mut report, "off_feature", q, Some(z));
            continue;
        }
        report.attached += 1;
        report.surface_t_min_mm = report.surface_t_min_mm.min(z);
        report.surface_t_max_mm = report.surface_t_max_mm.max(z);
        if engrave {
            // Material from the surface down to the next crossing (the far side of the wall).
            let floor = -params.depth_mm;
            let remaining = match it.next() {
                Some(exit) => floor - exit.t,
                None => f64::INFINITY,
            };
            if report.min_remaining_wall_mm.is_none_or(|m| remaining < m) {
                report.min_remaining_wall_mm = Some(remaining);
                report.min_remaining_wall_at_mm = Some(frame.to_world([q[0], q[1], floor]));
            }
            if on_grid {
                relief_sum += params.depth_mm + z;
                relief_n += 1;
            }
        } else if on_grid {
            relief_sum += params.depth_mm - z;
            relief_n += 1;
        }
    }
    report.mean_relief_mm = if relief_n > 0 { relief_sum / relief_n as f64 } else { 0.0 };
    if report.attached == 0 {
        report.surface_t_min_mm = 0.0;
        report.surface_t_max_mm = 0.0;
    }
    let failed = report.no_surface + report.floating + report.surface_above + report.obstructed + report.off_feature;
    if failed > 0 {
        let mut e = refuse(
            "edit_text_not_attached",
            "parameters.placement",
            format!(
                "{failed} of {} footprint samples are not attached: {} without a surface within {} mm, {} floating (largest gap {:.3} mm below the text plane), {} with the surface more than {dev} mm above it, {} obstructed, {} off the named feature. First: {}. Blender was not started.",
                report.samples,
                report.no_surface,
                a.search_mm,
                report.floating,
                report.max_gap_below_mm,
                report.surface_above,
                report.obstructed,
                report.off_feature,
                report.first_failure.clone().unwrap_or(Value::Null)
            ),
            1,
        );
        e.hint = "Put the anchor on the surface (the text plane is the anchor along the normal), keep the footprint on one flat or gently curved face, or declare a larger max_surface_deviation_mm with a matching overlap_mm.".into();
        return Err(e);
    }
    if engrave {
        let min_wall = params.min_wall_mm.unwrap_or(a.min_wall_mm);
        if let Some(m) = report.min_remaining_wall_mm
            && m < min_wall
        {
            let at = report.min_remaining_wall_at_mm.unwrap_or([0.0; 3]);
            let mut e = refuse(
                "edit_text_wall_too_thin",
                "parameters.depth_mm",
                format!(
                    "Engraving {} mm deep leaves {m:.3} mm of material under the groove floor near ({:.3}, {:.3}, {:.3}) mm; the minimum is {min_wall} mm. Blender was not started.",
                    params.depth_mm, at[0], at[1], at[2]
                ),
                1,
            );
            e.hint = "Engrave shallower, or place the text where the wall is thicker.".into();
            return Err(e);
        }
    }
    Ok(report)
}

/// Every native check that runs before Blender, and the adapter request.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan(
    parent: &ModelAsset,
    selected: &FaceSet,
    protected: &FaceSet,
    protected_names: &[(String, &FaceSet)],
    onto: Option<&FaceSet>,
    params: &TextParams,
    work: &mut Work,
) -> ModelResult<(TextPlan, BlenderParams)> {
    let p = profile();
    validate(params, &p)?;
    let (object, mesh_index) = whole_object(parent, selected)?;
    let (font, font_bytes, identity) = read_font(params, &p)?;
    let laid = lay_out(&font, params, &p)?;
    let area = laid.footprint.area_mm2();
    if !(area > 0.0) {
        return Err(invalid("parameters.text", "The footprint has no area"));
    }
    let legible = legibility(&laid, params, &p)?;
    let frame = Frame::new(params.placement.anchor_mm, params.placement.normal, params.placement.up)
        .map_err(|m| invalid("parameters.placement", m))?;
    let dev = params.max_surface_deviation_mm.unwrap_or(p.attachment.max_surface_deviation_mm);
    let overlap = params.overlap_mm.unwrap_or(p.attachment.overlap_mm);
    let t = match params.mode {
        TextMode::Emboss => [-overlap, params.depth_mm],
        TextMode::Engrave => [-params.depth_mm, overlap],
    };
    let mesh = &parent.meshes[mesh_index];
    let examined = protected_check(
        mesh,
        object,
        mesh_index,
        &frame,
        &laid.footprint,
        t,
        p.attachment.clearance_mm,
        p.outline.arc_tolerance_mm,
        protected,
        protected_names,
        work,
    )?;
    let attachment = probe_surface(mesh, object, mesh_index, &frame, &laid.footprint, params, t, dev, onto, &p, work)?;
    let expected = match params.mode {
        TextMode::Emboss => area * attachment.mean_relief_mm,
        TextMode::Engrave => -area * attachment.mean_relief_mm,
    };
    let contours = laid.footprint.contours_mm();
    let footprint_json = serde_json::to_vec(&json!({"schema":"3dp/model-text-footprint/1","units":"mm","frame":"text plane (u, v)",
        "orientation":"outer boundaries counter-clockwise, holes clockwise (NonZero union)","paths":contours}))
    .map_err(|e| invalid("footprint", e.to_string()))?;
    let footprint_sha256 = crate::evidence::hex_lower(&Sha256::digest(&footprint_json));
    let bounds = laid.footprint.bounds().unwrap_or([[0.0; 2]; 2]);
    let text_plan = TextPlan {
        schema: TEXT_SCHEMA,
        text: params.text.clone(),
        mode: params.mode,
        font: identity,
        object,
        frame,
        cap_height_mm: params.cap_height_mm,
        depth_mm: params.depth_mm,
        overlap_mm: overlap,
        max_surface_deviation_mm: dev,
        letter_spacing_mm: params.letter_spacing_mm,
        scale_mm_per_unit: laid.scale,
        operand_t_mm: t,
        glyphs: laid.glyphs,
        footprint_area_mm2: area,
        footprint_paths: contours.len(),
        footprint_vertices: laid.footprint.vertex_count(),
        footprint_bounds_mm: bounds,
        footprint_sha256,
        legibility: legible,
        protected_clearance_mm: p.attachment.clearance_mm,
        protected_faces_examined: examined,
        attachment,
        expected_volume_change_mm3: expected,
        profile_sha256: profile_sha256(),
        rule: "Glyph outlines from the declared font file are laid out natively; Blender builds the solid from that exact footprint and runs the Exact Boolean in whole mode; native gates judge the result",
    };
    // Unique visible characters for the FreeType cross-check.
    let mut unique: Vec<Value> = Vec::new();
    for g in &text_plan.glyphs {
        if g.area_units2 > 0.0 && !unique.iter().any(|u| u["character"] == g.character) {
            unique.push(json!({"character":g.character,"native_area_units2":g.area_units2}));
        }
    }
    let mut args = Map::new();
    args.insert("operation".into(), json!(match params.mode { TextMode::Emboss => "union", TextMode::Engrave => "difference" }));
    args.insert("frame".into(), json!({"origin":frame.origin,"u":frame.u,"v":frame.v,"n":frame.n}));
    args.insert("t_min_mm".into(), json!(t[0]));
    args.insert("t_max_mm".into(), json!(t[1]));
    args.insert("font_sha256".into(), json!(text_plan.font.sha256));
    args.insert("glyph_check".into(), json!(unique));
    args.insert("expected_operand_volume_mm3".into(), json!(area * (t[1] - t[0])));
    let adapter = BlenderParams {
        script: TEXT_SCRIPT.into(),
        mode: AdapterMode::Whole,
        args,
        budget: params.budget.clone(),
        halo_rings: 0,
        snap_tolerance_mm: None,
        thickness: None,
        patch: None,
        attachments: vec![
            Attachment { name: "font.ttf".into(), bytes: font_bytes },
            Attachment { name: "footprint.json".into(), bytes: footprint_json },
        ],
    };
    Ok((text_plan, adapter))
}

// ------------------------------------------------------------------ verification after Blender

#[derive(Clone, Debug, Serialize)]
pub struct TextReport {
    pub plan: TextPlan,
    pub volume_before_mm3: f64,
    pub volume_after_mm3: f64,
    pub volume_change_mm3: f64,
    pub volume_change_relative_error: f64,
    pub cap_area_mm2: f64,
    pub cap_area_relative_error: f64,
    pub shells_before: u64,
    pub shells_after: u64,
    pub glyph_cross_check: Vec<Value>,
    pub operand: Value,
    pub generated_faces: u64,
    pub generated_membership_sha256: String,
    pub retained_faces: u64,
    pub backend: Value,
    pub lineage: &'static str,
    pub does_not_establish: &'static str,
}

/// Connected components by shared exact vertex positions.
pub(super) fn shell_count(mesh: &Mesh, work: &mut Work) -> ModelResult<u64> {
    let n = mesh.positions.len();
    work.admit((n as u64) * (8 + 64))?;
    let mut class: Vec<u32> = vec![0; n];
    let mut seen: HashMap<[u64; 3], u32> = HashMap::with_capacity(n);
    for (i, p) in mesh.positions.iter().enumerate() {
        let key = p.map(|c| (c + 0.0).to_bits());
        let next = seen.len() as u32;
        class[i] = *seen.entry(key).or_insert(next);
    }
    let m = seen.len();
    drop(seen);
    let mut parent: Vec<u32> = (0..m as u32).collect();
    fn find(parent: &mut [u32], mut x: u32) -> u32 {
        while parent[x as usize] != x {
            parent[x as usize] = parent[parent[x as usize] as usize];
            x = parent[x as usize];
        }
        x
    }
    let mut used = vec![false; m];
    for (f, row) in mesh.triangles.iter().enumerate() {
        if f % 4096 == 0 {
            work.step(4096)?;
        }
        let c = row.map(|v| class[v as usize]);
        for &k in &c {
            used[k as usize] = true;
        }
        for k in 1..3 {
            let (a, b) = (find(&mut parent, c[0]), find(&mut parent, c[k]));
            if a != b {
                parent[a as usize] = b;
            }
        }
    }
    let roots = (0..m as u32).filter(|&x| used[x as usize] && find(&mut parent, x) == x).count();
    work.release((n as u64) * (8 + 64));
    Ok(roots as u64)
}

pub(super) fn verify(
    parent: &ModelAsset,
    candidate: &BlenderCandidate,
    plan: TextPlan,
    work: &mut Work,
) -> ModelResult<TextReport> {
    let p = profile();
    let v = &p.verification;
    let object = plan.object;
    let before_mesh = &parent.meshes[parent.objects[object].mesh];
    let after_mesh = &candidate.asset.meshes[candidate.asset.objects[object].mesh];
    let report = &candidate.report.script_report;
    // FreeType cross-check: Blender's FONT object scales glyphs by 1 / (head.yMax - head.yMin).
    let h2 = f64::from(plan.font.bbox_height_units).powi(2);
    let mut checks = Vec::new();
    let blender_glyphs = report["freetype"]["glyphs"].as_array().cloned().unwrap_or_default();
    for g in plan.glyphs.iter().filter(|g| g.area_units2 > 0.0) {
        if checks.iter().any(|c: &Value| c["character"] == g.character.as_str()) {
            continue;
        }
        let found = blender_glyphs.iter().find(|b| b["character"] == g.character.as_str());
        let Some(area) = found.and_then(|b| b["area"].as_f64()) else {
            return Err(refuse(
                "edit_text_glyph_mismatch",
                "blender.result",
                format!("Blender's FreeType reader reported no outline for {:?}", g.character),
                1,
            ));
        };
        let scaled = area * h2;
        let rel = (scaled - g.area_units2).abs() / g.area_units2;
        checks.push(json!({"character":g.character,"native_area_units2":g.area_units2,"freetype_area_units2":scaled,"relative_difference":rel}));
        if !(rel <= v.glyph_area_tolerance_fraction) {
            return Err(refuse(
                "edit_text_glyph_mismatch",
                "blender.result",
                format!(
                    "Glyph {:?}: Blender's FreeType area {scaled:.1} units² differs from the native {:.1} units² by {:.3}% (limit {}%): the two readers disagree about the glyph",
                    g.character,
                    g.area_units2,
                    rel * 100.0,
                    v.glyph_area_tolerance_fraction * 100.0
                ),
                1,
            ));
        }
    }
    let operand = report["operand"].clone();
    let expected_operand = plan.footprint_area_mm2 * (plan.operand_t_mm[1] - plan.operand_t_mm[0]);
    let operand_volume = operand["volume_mm3"].as_f64().unwrap_or(f64::NAN);
    if !((operand_volume - expected_operand).abs() <= v.volume_tolerance_fraction * expected_operand)
        || operand["closed"] != true
    {
        return Err(refuse(
            "edit_text_operand_mismatch",
            "blender.result",
            format!(
                "The glyph solid Blender built is not the declared prism: volume {operand_volume} mm³ against {expected_operand} mm³, closed {}",
                operand["closed"]
            ),
            1,
        ));
    }
    let before = super::transaction_blend::mesh_volume(before_mesh, work)?;
    let after = super::transaction_blend::mesh_volume(after_mesh, work)?;
    let change = after - before;
    let expected = plan.expected_volume_change_mm3;
    let rel = (change - expected).abs() / expected.abs();
    if !(rel <= v.volume_tolerance_fraction) {
        return Err(refuse(
            "edit_text_volume_mismatch",
            "blender.result",
            format!(
                "The enclosed volume changed by {change:.5} mm³; the footprint area {:.5} mm² times the probed relief predicts {expected:.5} mm³ ({:.3}% off, limit {}%)",
                plan.footprint_area_mm2,
                rel * 100.0,
                v.volume_tolerance_fraction * 100.0
            ),
            1,
        ));
    }
    // Generated glyph tops (emboss) or groove floors (engrave): faces facing +n on the plane.
    let frame = plan.frame;
    let t_cap = match plan.mode {
        TextMode::Emboss => plan.operand_t_mm[1],
        TextMode::Engrave => plan.operand_t_mm[0],
    };
    let cos = v.cap_normal_tolerance_deg.to_radians().cos();
    let mut cap = 0.0;
    let mut generated: Vec<u32> = Vec::new();
    for (f, origin) in candidate.faces.iter().enumerate() {
        if f % 4096 == 0 {
            work.step(4096)?;
        }
        if !matches!(origin, FaceOrigin::Generated { .. }) {
            continue;
        }
        generated.push(f as u32);
        let [a, b, c] = after_mesh.triangles[f].map(|i| after_mesh.positions[i as usize]);
        let nrm = cross([b[0] - a[0], b[1] - a[1], b[2] - a[2]], [c[0] - a[0], c[1] - a[1], c[2] - a[2]]);
        let len = norm(nrm);
        if len == 0.0 || dot(nrm, frame.n) / len < cos {
            continue;
        }
        if [a, b, c].iter().all(|q| (frame.to_frame(*q)[2] - t_cap).abs() <= v.cap_plane_tolerance_mm) {
            cap += len / 2.0;
        }
    }
    let cap_rel = (cap - plan.footprint_area_mm2).abs() / plan.footprint_area_mm2;
    if !(cap_rel <= v.cap_area_tolerance_fraction) {
        return Err(refuse(
            "edit_text_cap_area_mismatch",
            "blender.result",
            format!(
                "Generated {} faces cover {cap:.5} mm² on the plane t = {t_cap} mm; the footprint is {:.5} mm² ({:.3}% off, limit {}%)",
                match plan.mode { TextMode::Emboss => "glyph-top", TextMode::Engrave => "groove-floor" },
                plan.footprint_area_mm2,
                cap_rel * 100.0,
                v.cap_area_tolerance_fraction * 100.0
            ),
            1,
        ));
    }
    let shells_before = shell_count(before_mesh, work)?;
    let shells_after = shell_count(after_mesh, work)?;
    if shells_after > shells_before {
        return Err(refuse(
            "edit_text_detached",
            "blender.result",
            format!("The result has {shells_after} shells where the parent had {shells_before}: some lettering is not attached"),
            1,
        ));
    }
    let mut hasher = Sha256::new();
    for f in &generated {
        hasher.update(f.to_le_bytes());
    }
    let mapping = &candidate.report.mapping;
    Ok(TextReport {
        volume_before_mm3: before,
        volume_after_mm3: after,
        volume_change_mm3: change,
        volume_change_relative_error: rel,
        cap_area_mm2: cap,
        cap_area_relative_error: cap_rel,
        shells_before,
        shells_after,
        glyph_cross_check: checks,
        operand,
        generated_faces: generated.len() as u64,
        generated_membership_sha256: crate::evidence::hex_lower(&hasher.finalize()),
        retained_faces: mapping.retained_faces,
        backend: json!({"kind":"blender_adapter","native":false,"script":TEXT_SCRIPT,"mode":"whole"}),
        lineage: "Changed and new faces are generated/adapter (method blender_adapter) in the revision lineage; this effect names their membership (face indices of the published mesh, little-endian u32, sha256), the string and the font identity",
        does_not_establish: "Legibility after printing is not established by geometry or a render; adapter-generated faces are not native construction.",
        plan,
    })
}

pub fn contract() -> Value {
    json!({
        "schema":TEXT_SCHEMA,
        "parameters":["text","font","mode","cap_height_mm","depth_mm","placement","onto_feature","letter_spacing_mm","min_stroke_mm","min_gap_mm","min_wall_mm","max_surface_deviation_mm","overlap_mm","line_width","budget"],
        "selection":"Every face of one identity-placed object",
        "font":"{path, sha256}: a static TrueType (glyf) file; a different sha256 refuses with edit_text_font_changed (exit 5) before Blender starts. Read natively; laid out by advance widths, no kerning.",
        "placement":"anchor_mm is the middle of the cap height at the centre of the ink; normal points out of the surface; up is projected off the normal; the text reads left to right when looking along -normal",
        "legibility":"Stroke and gap widths by disk opening/closing of the footprint must reach max(min_stroke_mm or min_gap_mm, line width): edit_text_stroke_too_thin / edit_text_gap_too_narrow (exit 1) before Blender",
        "protected":"A protected face within clearance_mm of the operand refuses with edit_text_protected (exit 2) before Blender",
        "attachment":"Every footprint sample's ray along -normal must meet the surface within max_surface_deviation_mm of the anchor plane, unobstructed and on onto_feature when named (edit_text_not_attached, exit 1); an engraving must leave min_wall_mm under its floor (edit_text_wall_too_thin, exit 1)",
        "backend":{"kind":"blender_adapter","native":false,"script":TEXT_SCRIPT,"mode":"whole"},
        "verification":"Whole-mode stitch (protected faces bit-exact), FreeType glyph areas equal the native ones, operand is the declared prism, volume change equals footprint area x probed relief, generated cap faces cover the footprint, shell count does not grow; then all eight FM04 world checks",
        "profile":{"embedded":"rust-port/src/modeller/text/text-profile.toml","schema":PROFILE_SCHEMA,"sha256":profile_sha256(),"values":profile()},
        "does_not_establish":"Legibility after printing; adapter-generated faces are not native construction."
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_profile_parses() {
        let p = profile();
        assert!(p.legibility.line_width_mm > 0.0);
        assert!(p.attachment.overlap_mm >= p.attachment.max_surface_deviation_mm + p.attachment.min_embed_mm);
    }

    #[test]
    fn slab_clip_keeps_the_part_inside() {
        let tri = [[0.0, 0.0, -1.0], [1.0, 0.0, 1.0], [0.0, 1.0, 1.0]];
        let poly = clip_slab(tri, 0.0, 0.5);
        assert!(poly.len() >= 3);
        assert!(poly.iter().all(|p| p[2] >= -1e-12 && p[2] <= 0.5 + 1e-12));
        assert!(clip_slab(tri, 2.0, 3.0).is_empty());
    }
}
