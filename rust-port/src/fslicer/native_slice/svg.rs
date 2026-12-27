//! Per-layer SVG rendering of lifted deposition paths: the source section
//! outline underneath, one stroked path per role-coloured toolpath run, and an
//! optional under/overfill overlay from the raster coverage measurement.
//!
//! Layout constants and the role colour table follow the per-layer renderer
//! surveyed in `notes/R-rust-and-agentic.md` §4.3 (fable-slicer's ~60-line
//! renderer: TARGET_PX = 600, MARGIN = 12, flip Y, one path per toolpath).
//! No source was copied; the numbers are conventions, not code.
//!
//! An SVG is a picture of a measurement. It authorises nothing and proves no
//! native quality.
use super::diff::{Coverage, CoverageOptions, DiffError, Layer, Lifted, chains, coverage};
use serde::Serialize;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub const TARGET_PX: f64 = 600.0;
pub const MARGIN_PX: f64 = 12.0;
/// Vertical room for the legend and numbers under the drawing.
pub const LEGEND_PX: f64 = 14.0;

/// Role → stroke colour (R-rust §4.3). Unknown roles render grey.
pub fn role_colour(role: &str) -> &'static str {
    match role {
        "Outer wall" => "#1b5fb0",
        "Inner wall" => "#5fa8e8",
        "Overhang wall" => "#f59e16",
        "Internal solid infill" => "#2ca02c",
        "Top surface" => "#ed618c",
        "Bottom surface" => "#9e7333",
        "Sparse infill" => "#e08a2b",
        "Gap infill" => "#d65fb0",
        "Ironing" => "#bcbd22",
        "Support" | "Support interface" | "Support transition" => "#8c6bb1",
        "Bridge" => "#17becf",
        "Internal bridge" => "#1f8bb8",
        "Skirt" | "Brim" | "Prime tower" | "Custom" => "#999999",
        "Floating vertical shell" => "#3cb371",
        _ => "#777777",
    }
}
pub const UNDERFILL_COLOUR: &str = "#7fdbff"; // azure, as VWC's per-layer pages
pub const OVERFILL_COLOUR: &str = "#ff8c00"; // orange
pub const OUTLINE_FILL: &str = "#e9e9e9";
pub const OUTLINE_STROKE: &str = "#444444";

#[derive(Debug, Clone)]
pub struct SvgOptions {
    pub coverage: Option<CoverageOptions>,
    pub target_px: f64,
    /// Stroke width follows the bead width when known; otherwise this many px.
    pub fallback_stroke_px: f64,
}
impl Default for SvgOptions {
    fn default() -> Self {
        Self {
            coverage: None,
            target_px: TARGET_PX,
            fallback_stroke_px: 1.0,
        }
    }
}

struct Frame {
    min: [f64; 2],
    max: [f64; 2],
    scale: f64,
    width_px: f64,
    height_px: f64,
}
impl Frame {
    fn of(layer: &Layer, target_px: f64) -> Option<Self> {
        fn include(min: &mut [f64; 2], max: &mut [f64; 2], p: [f64; 2]) {
            min[0] = min[0].min(p[0]);
            min[1] = min[1].min(p[1]);
            max[0] = max[0].max(p[0]);
            max[1] = max[1].max(p[1]);
        }
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        if let Some(outline) = &layer.outline {
            for region in &outline.regions {
                for p in region.outer.iter().chain(region.holes.iter().flatten()) {
                    include(&mut min, &mut max, *p);
                }
            }
        }
        // Auxiliary strokes (purge lines, skirts) sit at the plate edge; they
        // stay in the legend but do not set the frame when model paths or an
        // outline exist.
        let auxiliary = |role: &str| matches!(role, "Custom" | "Unknown" | "Skirt" | "Brim" | "Prime tower");
        for span in layer.spans.iter().filter(|s| !auxiliary(&s.role)) {
            include(&mut min, &mut max, span.start);
            include(&mut min, &mut max, span.end);
        }
        if !min[0].is_finite() {
            for span in &layer.spans {
                include(&mut min, &mut max, span.start);
                include(&mut min, &mut max, span.end);
            }
        }
        if !min[0].is_finite() {
            return None;
        }
        let w = (max[0] - min[0]).max(1e-3);
        let h = (max[1] - min[1]).max(1e-3);
        let scale = target_px / w.max(h);
        Some(Self {
            min,
            max,
            scale,
            width_px: w * scale + 2.0 * MARGIN_PX,
            height_px: h * scale + 2.0 * MARGIN_PX,
        })
    }
    fn x(&self, x: f64) -> f64 {
        MARGIN_PX + (x - self.min[0]) * self.scale
    }
    fn y(&self, y: f64) -> f64 {
        MARGIN_PX + (self.max[1] - y) * self.scale
    }
}

fn fmt(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn ring_path(frame: &Frame, ring: &[[f64; 2]], out: &mut String) {
    for (i, p) in ring.iter().enumerate() {
        let _ = write!(out, "{}{} {}", if i == 0 { "M" } else { "L" }, fmt(frame.x(p[0])), fmt(frame.y(p[1])));
    }
    out.push('Z');
}

#[derive(Debug, Clone, Serialize)]
pub struct LayerRender {
    pub index: usize,
    pub z_mm: f64,
    pub file: String,
    pub paths: usize,
    pub roles: Vec<String>,
    pub outline: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underfill_fraction: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overfill_fraction: Option<f64>,
    pub bytes: usize,
}

/// Renders one layer. `coverage` is drawn when given (azure underfill, orange
/// overfill cells, merged per raster row).
pub fn render_layer(layer: &Layer, coverage: Option<&Coverage>, options: &SvgOptions) -> String {
    let mut svg = String::new();
    let Some(frame) = Frame::of(layer, options.target_px) else {
        let _ = write!(
            svg,
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"40\"><text x=\"4\" y=\"24\" font-family=\"monospace\" font-size=\"12\">layer {} z {:.3}: nothing to draw</text></svg>\n",
            layer.index, layer.z_mm
        );
        return svg;
    };
    let mut roles: Vec<&String> = layer.roles.keys().collect();
    roles.sort();
    let legend_rows = roles.len() + 2;
    let total_h = frame.height_px + LEGEND_PX * legend_rows as f64 + 6.0;
    let _ = write!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\">\n",
        fmt(frame.width_px), fmt(total_h), fmt(frame.width_px), fmt(total_h)
    );
    let _ = write!(svg, "<rect width=\"100%\" height=\"100%\" fill=\"white\"/>\n");
    if let Some(outline) = &layer.outline {
        let mut d = String::new();
        for region in &outline.regions {
            ring_path(&frame, &region.outer, &mut d);
            for hole in &region.holes {
                ring_path(&frame, hole, &mut d);
            }
        }
        let _ = write!(
            svg,
            "<path id=\"outline\" d=\"{d}\" fill=\"{OUTLINE_FILL}\" fill-rule=\"evenodd\" stroke=\"{OUTLINE_STROKE}\" stroke-width=\"0.8\"/>\n"
        );
    }
    // One <path> per run of consecutive same-role spans that chain end to start.
    let mut i = 0;
    while i < layer.spans.len() {
        let first = &layer.spans[i];
        let width_px = first
            .footprint_width_mm()
            .map_or(options.fallback_stroke_px, |w| (w * frame.scale).max(0.5));
        let mut d = format!("M{} {}", fmt(frame.x(first.start[0])), fmt(frame.y(first.start[1])));
        let mut j = i;
        loop {
            let s = &layer.spans[j];
            let _ = write!(d, "L{} {}", fmt(frame.x(s.end[0])), fmt(frame.y(s.end[1])));
            let next = layer.spans.get(j + 1);
            match next {
                Some(n) if chains(s, n) && n.width_mm == s.width_mm => j += 1,
                _ => break,
            }
        }
        let _ = write!(
            svg,
            "<path class=\"{}\" d=\"{d}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\" stroke-linecap=\"round\" stroke-linejoin=\"round\" stroke-opacity=\"0.85\"/>\n",
            first.role.replace(' ', "_"),
            role_colour(&first.role),
            fmt(width_px)
        );
        i = j + 1;
    }
    // The under/overfill cells go on top of the paths, as VWC draws them.
    if let Some(c) = coverage {
        let cell_px = c.cell_mm * frame.scale;
        for (name, colour, runs) in [
            ("underfill", UNDERFILL_COLOUR, &c.underfill_runs),
            ("overfill", OVERFILL_COLOUR, &c.overfill_runs),
        ] {
            let _ = write!(svg, "<g id=\"{name}\" fill=\"{colour}\" fill-opacity=\"0.8\">\n");
            for (row, x0, x1) in &runs.runs {
                let x = frame.x(c.origin_mm[0] + *x0 as f64 * c.cell_mm);
                let y_top = frame.y(c.origin_mm[1] + (*row as f64 + 1.0) * c.cell_mm);
                let _ = write!(
                    svg,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"/>",
                    fmt(x), fmt(y_top), fmt((x1 - x0) as f64 * cell_px), fmt(cell_px)
                );
            }
            svg.push_str("</g>\n");
        }
    }
    let mut y = frame.height_px + LEGEND_PX;
    let _ = write!(
        svg,
        "<text x=\"{}\" y=\"{}\" font-family=\"monospace\" font-size=\"10\">layer {} z {:.3} mm  paths {}  length {:.1} mm  {:.3} mm3{}</text>\n",
        fmt(MARGIN_PX), fmt(y), layer.index, layer.z_mm, layer.total.paths, layer.total.length_mm, layer.total.mm3,
        match coverage {
            Some(c) => format!("  underfill {:.2}%  overfill {:.2}%  (raster {:.0} um)", c.underfill_fraction * 100.0, c.overfill_fraction * 100.0, c.cell_mm * 1000.0),
            None => String::new(),
        }
    );
    for role in roles {
        y += LEGEND_PX;
        let stats = &layer.roles[role];
        let _ = write!(
            svg,
            "<rect x=\"{}\" y=\"{}\" width=\"10\" height=\"10\" fill=\"{}\"/><text x=\"{}\" y=\"{}\" font-family=\"monospace\" font-size=\"10\">{}: {} paths, {:.1} mm, {:.3} mm3{}</text>\n",
            fmt(MARGIN_PX), fmt(y - 9.0), role_colour(role), fmt(MARGIN_PX + 14.0), fmt(y), role, stats.paths, stats.length_mm, stats.mm3,
            if stats.width_unknown_paths > 0 { format!(" ({} without width)", stats.width_unknown_paths) } else { String::new() }
        );
    }
    if coverage.is_some() {
        y += LEGEND_PX;
        let _ = write!(
            svg,
            "<rect x=\"{}\" y=\"{}\" width=\"10\" height=\"10\" fill=\"{UNDERFILL_COLOUR}\"/><text x=\"{}\" y=\"{}\" font-family=\"monospace\" font-size=\"10\">underfill</text><rect x=\"{}\" y=\"{}\" width=\"10\" height=\"10\" fill=\"{OVERFILL_COLOUR}\"/><text x=\"{}\" y=\"{}\" font-family=\"monospace\" font-size=\"10\">overfill</text>\n",
            fmt(MARGIN_PX), fmt(y - 9.0), fmt(MARGIN_PX + 14.0), fmt(y), fmt(MARGIN_PX + 90.0), fmt(y - 9.0), fmt(MARGIN_PX + 104.0), fmt(y)
        );
    }
    svg.push_str("</svg>\n");
    svg
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderIndex {
    pub schema: &'static str,
    pub source: super::diff::LiftedSource,
    pub layers: Vec<LayerRender>,
    pub rendered: usize,
    pub total_layers: usize,
    pub coverage_cell_um: Option<f64>,
    pub diagnostics: Vec<String>,
}

/// Writes `layer_NNNN.svg` for the selected layers (all when `None`) and an
/// `index.json` next to them. Existing files are overwritten deliberately:
/// the directory is a render target, not evidence.
pub fn render_all(
    lifted: &Lifted,
    dir: &Path,
    selection: Option<&[usize]>,
    options: &SvgOptions,
) -> Result<RenderIndex, DiffError> {
    fs::create_dir_all(dir).map_err(|e| DiffError {
        code: "io_error".into(),
        message: e.to_string(),
    })?;
    let mut layers = Vec::new();
    let mut diagnostics = Vec::new();
    for layer in &lifted.layers {
        if selection.is_some_and(|s| !s.contains(&layer.index)) {
            continue;
        }
        let cov = match &options.coverage {
            Some(c) => match coverage(layer, c) {
                Ok(v) => v,
                Err(e) => {
                    diagnostics.push(format!("layer {}: coverage not computed: {e}", layer.index));
                    None
                }
            },
            None => None,
        };
        let svg = render_layer(layer, cov.as_ref(), options);
        let file = format!("layer_{:04}.svg", layer.index);
        fs::write(dir.join(&file), &svg).map_err(|e| DiffError {
            code: "io_error".into(),
            message: e.to_string(),
        })?;
        layers.push(LayerRender {
            index: layer.index,
            z_mm: layer.z_mm,
            file,
            paths: layer.total.paths,
            roles: layer.roles.keys().cloned().collect(),
            outline: layer.outline.is_some(),
            underfill_fraction: cov.as_ref().map(|c| c.underfill_fraction),
            overfill_fraction: cov.as_ref().map(|c| c.overfill_fraction),
            bytes: svg.len(),
        });
    }
    let index = RenderIndex {
        schema: "3dp/layer-svg-index/1",
        source: lifted.source.clone(),
        rendered: layers.len(),
        total_layers: lifted.layers.len(),
        layers,
        coverage_cell_um: options.coverage.as_ref().map(|c| c.cell_um),
        diagnostics,
    };
    let text = serde_json::to_string_pretty(&index).map_err(|e| DiffError {
        code: "invalid_document".into(),
        message: e.to_string(),
    })?;
    fs::write(dir.join("index.json"), text).map_err(|e| DiffError {
        code: "io_error".into(),
        message: e.to_string(),
    })?;
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::super::diff::{Outline, Region, RoleStats, Span};
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn a_layer_renders_outline_then_role_coloured_paths_and_a_legend() {
        let span = Span {
            start: [0.0, 0.0],
            end: [4.0, 0.0],
            z_mm: 0.2,
            role: "Outer wall".into(),
            width_mm: Some(0.42),
            height_mm: Some(0.2),
            mm3: 4.0 * 0.42 * 0.2,
            filament_mm: 0.1,
            source_line: Some(7),
        };
        let mut roles = BTreeMap::new();
        let mut stats = RoleStats::default();
        stats.paths = 1;
        stats.length_mm = 4.0;
        stats.mm3 = span.mm3;
        stats.area_mm2 = 4.0 * 0.42;
        roles.insert("Outer wall".to_owned(), stats.clone());
        let layer = Layer {
            index: 3,
            z_mm: 0.68,
            roles,
            total: stats,
            outline: Some(Outline {
                slab_index: 3,
                regions: vec![Region {
                    outer: vec![[0.0, -1.0], [4.0, -1.0], [4.0, 1.0], [0.0, 1.0]],
                    holes: vec![],
                }],
                area_mm2: 8.0,
            }),
            spans: vec![span],
        };
        let svg = render_layer(&layer, None, &SvgOptions::default());
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        let outline_at = svg.find("id=\"outline\"").expect("outline drawn");
        let path_at = svg.find("class=\"Outer_wall\"").expect("role path drawn");
        assert!(outline_at < path_at, "outline is drawn under the paths");
        assert!(svg.contains("stroke=\"#1b5fb0\""));
        assert!(svg.contains("layer 3 z 0.680 mm"));
        assert!(svg.contains("Outer wall: 1 paths"));
        assert!(svg.ends_with("</svg>\n"));
    }

    #[test]
    fn colours_follow_the_r_rust_table() {
        assert_eq!(role_colour("Bridge"), "#17becf");
        assert_eq!(role_colour("Gap infill"), "#d65fb0");
        assert_eq!(role_colour("Skirt"), "#999999");
        assert_eq!(role_colour("something new"), "#777777");
    }
}
