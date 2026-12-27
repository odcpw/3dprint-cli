//! Typed, layered deposition from the slice's own G-code, through the existing bounded
//! `toolpaths::Parser`. Only model and support extrusions are retained, in compact form.
//! A budget stop keeps the layers read completely before it and says where it stopped.
use crate::toolpaths::{self, Parser};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    OuterWall,
    OverhangWall,
    Bridge,
    ModelOther,
    Support,
    SupportInterface,
}
impl Role {
    pub fn is_model(self) -> bool {
        matches!(
            self,
            Self::OuterWall | Self::OverhangWall | Self::Bridge | Self::ModelOther
        )
    }
    pub fn is_support(self) -> bool {
        matches!(self, Self::Support | Self::SupportInterface)
    }
    fn of(role: &str) -> Option<Self> {
        match role {
            "Outer wall" => Some(Self::OuterWall),
            "Overhang wall" => Some(Self::OverhangWall),
            "Bridge" => Some(Self::Bridge),
            "Support" | "Support transition" => Some(Self::Support),
            "Support interface" => Some(Self::SupportInterface),
            other if toolpaths::is_model_role(other) => Some(Self::ModelOther),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Seg {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub z: f32,
    /// Width from the slicer's `; WIDTH`/`LINE_WIDTH` comment (0 when absent).
    pub w: f32,
    /// Width measured from the extrusion amount: filament volume / (XY length x layer
    /// height), as a stadium bead section (area = (w - h) h + pi h^2 / 4). 0 when the
    /// filament diameter, layer height or length is unknown.
    pub we: f32,
    pub line: u32,
    pub role: Role,
}

#[derive(Clone, Debug)]
pub struct Layer {
    /// 0-based print layer (the first `CHANGE_LAYER` is layer 0).
    pub index: usize,
    pub z_top: f64,
    pub height: f64,
    pub segs: std::ops::Range<usize>,
    pub first_line: usize,
    pub last_line: usize,
}
impl Layer {
    pub fn z_bottom(&self) -> f64 {
        self.z_top - self.height
    }
    pub fn z_mid(&self) -> f64 {
        self.z_top - 0.5 * self.height
    }
}

pub struct Gcode {
    pub layers: Vec<Layer>,
    pub segs: Vec<Seg>,
    /// Slicer configuration comments (`; key = value`), last occurrence of each key.
    pub config: BTreeMap<String, String>,
    pub lines_read: usize,
    pub lines_total: usize,
    /// Layer markers in the whole file (counted before any budget applies).
    pub layers_total: usize,
    pub layers_announced: usize,
    pub complete: bool,
    pub stop_reason: Option<String>,
    pub parser_issue_count: usize,
    pub parser_issues: Vec<Value>,
}

pub struct GcodeLimits {
    pub max_lines: usize,
    pub max_segments: usize,
    pub max_layers: usize,
    pub deadline: Instant,
}

/// Configuration keys the feedback reads from the slice itself.
pub const CONFIG_KEYS: [&str; 20] = [
    "outer_wall_line_width",
    "line_width",
    "nozzle_diameter",
    "layer_height",
    "initial_layer_print_height",
    "initial_layer_line_width",
    "support_object_xy_distance",
    "support_top_z_distance",
    "support_bottom_z_distance",
    "support_line_width",
    "enable_support",
    "support_on_build_plate_only",
    "support_threshold_angle",
    "support_type",
    "elefant_foot_compensation",
    "xy_contour_compensation",
    "wall_loops",
    "detect_thin_wall",
    "filament_diameter",
    "wall_generator",
];

/// Bead width from deposited filament length `e_mm` over XY length `len_mm` at layer height
/// `h_mm`, for a stadium section: A = (w - h) h + pi h^2 / 4, so w = A / h + h (1 - pi / 4).
pub fn extrusion_width(e_mm: f64, len_mm: f64, h_mm: f64, filament_diameter_mm: f64) -> Option<f64> {
    if !(e_mm > 0.0 && len_mm > 1e-6 && h_mm > 0.0 && filament_diameter_mm > 0.0) {
        return None;
    }
    let area = e_mm * std::f64::consts::PI * 0.25 * filament_diameter_mm * filament_diameter_mm / len_mm;
    Some(area / h_mm + h_mm * (1.0 - std::f64::consts::FRAC_PI_4))
}

fn config_line(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix(';')?.trim();
    let (key, value) = body.split_once(" = ")?;
    let key = key.trim();
    CONFIG_KEYS.contains(&key).then_some((key, value.trim()))
}

fn number_after<'a>(note: &'a str, prefix: &str) -> Option<f64> {
    note.strip_prefix(prefix)
        .and_then(|tail| tail.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
}

pub fn read(bytes: &[u8], limits: &GcodeLimits) -> Result<Gcode, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut config = BTreeMap::new();
    let mut lines_total = 0usize;
    let mut layers_total = 0usize;
    for line in text.lines() {
        lines_total += 1;
        if line.starts_with(';') {
            let note = line[1..].trim();
            if note == "CHANGE_LAYER" || note == "LAYER_CHANGE" {
                layers_total += 1;
            } else if let Some((key, value)) = config_line(line) {
                config.insert(key.to_owned(), value.to_owned());
            }
        }
    }
    let mut parser = Parser::new(1.0, 0.01, limits.max_lines.max(1))?;
    let mut layers: Vec<Layer> = Vec::new();
    let mut segs: Vec<Seg> = Vec::new();
    let mut announced = 0usize;
    let mut pending_z: Option<f64> = None;
    let mut pending_h: Option<f64> = None;
    let mut stop_reason = None;
    let mut lines_read = 0usize;
    // Segments of the layer being read; committed when the next layer starts or at the end.
    let mut current: Option<Layer> = None;
    let default_h = config
        .get("layer_height")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.2);
    // A multi-filament list gives the first (single-extruder Q2 slices name one).
    let filament_d = config
        .get("filament_diameter")
        .and_then(|v| v.split([',', ';']).next())
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);
    let commit = |layer: Option<Layer>, layers: &mut Vec<Layer>, segs: &Vec<Seg>| {
        if let Some(mut layer) = layer {
            layer.segs.end = segs.len();
            layers.push(layer);
        }
    };
    for (i, line) in text.lines().enumerate() {
        let number = i + 1;
        if number > limits.max_lines {
            stop_reason = Some(format!("max_gcode_lines {} reached", limits.max_lines));
            break;
        }
        if number % 65_536 == 0 && Instant::now() >= limits.deadline {
            stop_reason = Some("elapsed-time budget reached while reading G-code".into());
            break;
        }
        lines_read = number;
        let note = line.split_once(';').map(|(_, n)| n.trim()).unwrap_or("");
        if note == "CHANGE_LAYER" || note == "LAYER_CHANGE" {
            announced += 1;
            if announced > limits.max_layers {
                // The layer before this marker was read completely.
                commit(current.take(), &mut layers, &segs);
                stop_reason = Some(format!("max_layers {} reached", limits.max_layers));
                break;
            }
            commit(current.take(), &mut layers, &segs);
            pending_z = None;
            pending_h = None;
            current = Some(Layer {
                index: announced - 1,
                z_top: f64::NAN,
                height: f64::NAN,
                segs: segs.len()..segs.len(),
                first_line: number,
                last_line: number,
            });
        } else if let Some(z) = number_after(note, "Z_HEIGHT:").or_else(|| number_after(note, "Z:"))
        {
            if pending_z.is_none() {
                pending_z = Some(z);
                if let Some(layer) = current.as_mut() {
                    layer.z_top = z;
                }
            }
        } else if let Some(h) =
            number_after(note, "LAYER_HEIGHT:").or_else(|| number_after(note, "HEIGHT:"))
            && pending_h.is_none()
        {
            pending_h = Some(h);
            if let Some(layer) = current.as_mut() {
                layer.height = h;
            }
        }
        let produced = parser.consume(number, line)?;
        if let Some(layer) = current.as_mut() {
            layer.last_line = number;
            for s in produced {
                let Some(role) = Role::of(&s.role) else {
                    continue;
                };
                if segs.len() >= limits.max_segments {
                    stop_reason = Some(format!("max_segments {} reached", limits.max_segments));
                    break;
                }
                let len = (s.end[0] - s.start[0]).hypot(s.end[1] - s.start[1]);
                let h = s.height_mm.or(pending_h).unwrap_or(default_h);
                let we = filament_d
                    .and_then(|d| extrusion_width(s.extrusion_mm, len, h, d))
                    .unwrap_or(0.0);
                segs.push(Seg {
                    a: [s.start[0] as f32, s.start[1] as f32],
                    b: [s.end[0] as f32, s.end[1] as f32],
                    z: s.end[2] as f32,
                    w: s.width_mm.unwrap_or(0.0) as f32,
                    we: we as f32,
                    line: number as u32,
                    role,
                });
            }
            if stop_reason.is_some() {
                break;
            }
        }
    }
    let complete = stop_reason.is_none();
    if complete {
        commit(current.take(), &mut layers, &segs);
    } else if let Some(partial) = current.take() {
        // The partially read layer is not examined; drop its segments.
        segs.truncate(partial.segs.start);
    }
    // Missing comments: derive from the deposited model/support z.
    for layer in &mut layers {
        if !layer.z_top.is_finite() {
            layer.z_top = segs[layer.segs.clone()]
                .iter()
                .map(|s| s.z as f64)
                .fold(f64::NAN, f64::max);
        }
        if !layer.height.is_finite() {
            layer.height = default_h;
        }
    }
    layers.retain(|l| l.z_top.is_finite());
    Ok(Gcode {
        layers,
        segs,
        config,
        lines_read,
        lines_total,
        layers_total,
        layers_announced: announced,
        complete,
        stop_reason,
        parser_issue_count: parser.issue_count,
        parser_issues: parser.issues.clone(),
    })
}

impl Gcode {
    pub fn config_f64(&self, key: &str) -> Option<f64> {
        self.config
            .get(key)
            .and_then(|v| v.trim_end_matches('%').parse::<f64>().ok())
            .filter(|v| v.is_finite())
    }
    pub fn summary(&self) -> Value {
        json!({
            "lines_total": self.lines_total, "lines_read": self.lines_read,
            "layers_total": self.layers_total, "layers_read": self.layers.len(),
            "segments_retained": self.segs.len(), "complete": self.complete,
            "stop_reason": self.stop_reason,
            "parser_issue_count": self.parser_issue_count, "parser_issues": self.parser_issues,
            "config": self.config,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn limits() -> GcodeLimits {
        GcodeLimits {
            max_lines: 1000,
            max_segments: 1000,
            max_layers: 100,
            deadline: Instant::now() + Duration::from_secs(60),
        }
    }
    const SAMPLE: &str = "; HEADER\nG90\nM83\nT0\nG1 X0 Y0 Z0.2 F600\n; CHANGE_LAYER\n; Z_HEIGHT: 0.2\n; LAYER_HEIGHT: 0.2\n; FEATURE: Outer wall\n; LINE_WIDTH: 0.42\nG1 X10 Y0 E1\n; FEATURE: Support\nG1 X10 Y5 E0.5\n; CHANGE_LAYER\n; Z_HEIGHT: 0.36\n; LAYER_HEIGHT: 0.16\nG1 Z0.36\n; FEATURE: Sparse infill\nG1 X0 Y5 E1\n; FEATURE: Skirt\nG1 X0 Y0 E1\n; outer_wall_line_width = 0.42\n; support_object_xy_distance = 0.35\n";

    #[test]
    fn layers_roles_and_config_come_from_the_file() {
        let g = read(SAMPLE.as_bytes(), &limits()).unwrap();
        assert!(g.complete);
        assert_eq!(g.layers.len(), 2);
        assert_eq!(g.layers[0].z_top, 0.2);
        assert_eq!(g.layers[1].height, 0.16);
        let roles: Vec<Role> = g.segs.iter().map(|s| s.role).collect();
        // The skirt is neither model nor support and is not retained.
        assert_eq!(roles, [Role::OuterWall, Role::Support, Role::ModelOther]);
        assert_eq!(g.segs[0].line, 11);
        assert_eq!(g.config_f64("support_object_xy_distance"), Some(0.35));
    }

    #[test]
    fn bead_width_is_measured_from_the_extrusion_amount() {
        // 0.42 x 0.16 stadium bead over 10 mm: A = 0.26 x 0.16 + pi 0.0064 = 0.061706 mm^2;
        // filament length E = A x 10 / (pi 1.75^2 / 4).
        let area = (0.42 - 0.16) * 0.16 + std::f64::consts::PI * 0.16 * 0.16 / 4.0;
        let e = area * 10.0 / (std::f64::consts::PI * 1.75 * 1.75 / 4.0);
        let w = extrusion_width(e, 10.0, 0.16, 1.75).unwrap();
        assert!((w - 0.42).abs() < 1e-12, "{w}");
        assert_eq!(extrusion_width(e, 0.0, 0.16, 1.75), None);
        assert_eq!(extrusion_width(0.0, 10.0, 0.16, 1.75), None);
        // Through the reader: a 0.3 mm bead whose comment says 0.42 is measured as 0.3.
        let a3 = (0.3 - 0.2) * 0.2 + std::f64::consts::PI * 0.04 / 4.0;
        let e3 = a3 * 10.0 / (std::f64::consts::PI * 1.75 * 1.75 / 4.0);
        let text = format!("M83\nT0\nG1 X0 Y0 Z0.2 F600\n; CHANGE_LAYER\n; Z_HEIGHT: 0.2\n; LAYER_HEIGHT: 0.2\n; FEATURE: Outer wall\n; LINE_WIDTH: 0.42\nG1 X10 Y0 E{e3:.6}\n; filament_diameter = 1.75\n");
        let g = read(text.as_bytes(), &limits()).unwrap();
        assert_eq!(g.segs.len(), 1);
        assert!((g.segs[0].we - 0.3).abs() < 1e-4, "{}", g.segs[0].we);
        assert!((g.segs[0].w - 0.42).abs() < 1e-6);
        // Without the filament diameter the width is unknown, never invented.
        let g = read(text.replace("; filament_diameter = 1.75", "").as_bytes(), &limits()).unwrap();
        assert_eq!(g.segs[0].we, 0.0);
    }

    #[test]
    fn a_budget_stop_drops_the_partial_layer_and_says_so() {
        let mut l = limits();
        l.max_lines = 16;
        let g = read(SAMPLE.as_bytes(), &l).unwrap();
        assert!(!g.complete);
        assert_eq!(g.layers.len(), 1, "only the fully read first layer is kept");
        assert!(g.stop_reason.unwrap().contains("max_gcode_lines"));
        assert!(g.segs.iter().all(|s| s.line < 14));
        let mut l = limits();
        l.max_layers = 1;
        let g = read(SAMPLE.as_bytes(), &l).unwrap();
        assert!(!g.complete);
        assert_eq!(g.layers.len(), 1, "the layer before the second marker is complete");
        assert_eq!(g.layers_total, 2);
        assert_eq!(g.segs.len(), 2);
    }
}
