//! Post processing of the physical print simulator: located features, fits and surfaces.

pub mod analysis;
pub mod features;
pub mod mesh;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MODEL_CODES: [i8; 4] = [0, 1, 2, 3];
pub const SUPPORT_CODES: [i8; 2] = [4, 5];
pub const AUX_CODE: i8 = 6;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SimView {
    // Simulation.FLOAT_FIELDS
    pub x0: Vec<f64>,
    pub y0: Vec<f64>,
    pub x1: Vec<f64>,
    pub y1: Vec<f64>,
    pub z: Vec<f64>,
    pub width: Vec<f64>,
    pub height: Vec<f64>,
    pub area: Vec<f64>,
    pub support: Vec<f64>,
    pub lateral: Vec<f64>,
    pub gap: Vec<f64>,
    pub substrate_c: Vec<f64>,
    pub weld: Vec<f64>,
    pub sag: Vec<f64>,
    pub droop: Vec<f64>,
    pub flow: Vec<f64>,
    pub value: Vec<f64>,
    pub melt_c: Vec<f64>,
    pub flow_ratio: Vec<f64>,
    pub fill_top: Vec<f64>,
    pub fill_bottom: Vec<f64>,
    pub bulge: Vec<f64>,
    pub off_x: Vec<f64>,
    pub off_y: Vec<f64>,
    pub cmd_flow: Vec<f64>,
    pub width0: Vec<f64>,
    pub weld_lumped: Vec<f64>,
    pub contact: Vec<f64>,
    pub vit_sub: Vec<f64>,
    pub ambient_at_deposition: Vec<f64>,
    // Simulation.INT_FIELDS, BYTE_FIELDS, plus per-element arrays constructed at finalization.
    pub line: Vec<i32>,
    pub tool: Vec<u32>,
    pub chains: Vec<i32>,
    pub under: Vec<i32>,
    pub cls: Vec<i8>,
    pub rests: Vec<i8>,
    pub severity: Vec<i8>,
    pub regime: Vec<i8>,
    pub outer: Vec<i8>,
    pub depth: Vec<i32>,
    pub t: Vec<f64>,
    pub object_id: Vec<i32>,
    pub object_names: Vec<String>,
    pub strings: Vec<Value>,
    pub blobs: Vec<Value>,
    pub model: Value,
    pub look: Value,
    pub settings: Value,
    pub limits: Value,
    pub flags: Vec<i32>,
    pub region: Option<[[f64; 3]; 2]>,
    pub ambient: f64,
    pub glass: f64,
    pub element_mm: f64,
    pub raster_mm: f64,
}

impl SimView {
    pub fn len(&self) -> usize {
        self.z.len()
    }
    pub fn is_empty(&self) -> bool {
        self.z.is_empty()
    }
    pub fn piece(&self, k: usize) -> f64 {
        (self.x1[k] - self.x0[k]).hypot(self.y1[k] - self.y0[k])
    }
    pub fn in_region(&self, k: usize) -> bool {
        let Some([low, high]) = self.region else {
            return true;
        };
        let p = [
            (self.x0[k] + self.x1[k]) / 2.0,
            (self.y0[k] + self.y1[k]) / 2.0,
            self.z[k],
        ];
        (0..3).all(|i| low[i] <= p[i] && p[i] <= high[i])
    }
    pub fn visible(&self, k: usize, include_support: bool, include_bottom: bool) -> bool {
        if self.cls[k] == AUX_CODE || !self.in_region(k) {
            return false;
        }
        if SUPPORT_CODES.contains(&self.cls[k]) {
            return include_support;
        }
        if self.outer[k] != 0 || self.depth[k] <= 3 {
            return true;
        }
        if self.rests[k] == 0 || self.rests[k] == 2 || self.support[k] < 0.9 {
            return true;
        }
        include_bottom && self.rests[k] == 3
    }
    pub fn risk_colour(&self, k: usize) -> [u8; 3] {
        match self.severity[k] {
            2 => [215, 38, 61],
            1 => [242, 169, 59],
            _ if SUPPORT_CODES.contains(&self.cls[k]) => [127, 138, 153],
            _ => [217, 212, 199],
        }
    }
    pub fn validate_lengths(&self) -> Result<(), String> {
        let n = self.len();
        macro_rules! check { ($($v:ident),+ $(,)?) => {
            $(if self.$v.len() != n { return Err(format!("{} length {} differs from z length {n}", stringify!($v), self.$v.len())); })+
        }}
        check!(
            x0,
            y0,
            x1,
            y1,
            width,
            height,
            area,
            support,
            lateral,
            gap,
            substrate_c,
            weld,
            sag,
            droop,
            flow,
            value,
            melt_c,
            flow_ratio,
            fill_top,
            fill_bottom,
            bulge,
            off_x,
            off_y,
            cmd_flow,
            width0,
            weld_lumped,
            contact,
            vit_sub,
            ambient_at_deposition,
            line,
            chains,
            under,
            cls,
            rests,
            severity,
            regime,
            outer,
            depth,
            t,
            object_id
        );
        if !self.tool.is_empty() && self.tool.len() != n {
            return Err(format!(
                "tool length {} differs from z length {n}",
                self.tool.len()
            ));
        }
        if self
            .object_id
            .iter()
            .any(|&id| id < 0 || id as usize >= self.object_names.len())
        {
            return Err("object_id exceeds object_names".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}

impl SimFailure {
    pub fn new(code: &'static str, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code,
        }
    }
}
