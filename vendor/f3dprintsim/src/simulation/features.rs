//! Located toolpath features and planar photograph measurements.

use super::{MODEL_CODES, SUPPORT_CODES, SimFailure, SimView};
use serde_json::{Value, json};
use std::collections::HashSet;

const KINDS: &[&str] = &[
    "extent",
    "opening",
    "width",
    "height",
    "sag",
    "weld",
    "ringing",
    "flow_ratio",
    "volume",
];

fn fail(code: &'static str, message: impl Into<String>) -> SimFailure {
    SimFailure::new(code, message, 2)
}
fn number(value: &Value, name: &str, positive: bool) -> Result<f64, SimFailure> {
    let n = value.as_f64().ok_or_else(|| {
        fail(
            "invalid_argument",
            format!("{name} must be a finite number."),
        )
    })?;
    if !n.is_finite() || (positive && n <= 0.0) {
        return Err(fail(
            "invalid_argument",
            format!(
                "{name} must be a finite {}number.",
                if positive { "positive " } else { "" }
            ),
        ));
    }
    Ok(n)
}
fn triplet(value: &Value, name: &str) -> Result<[f64; 3], SimFailure> {
    let a = value
        .as_array()
        .ok_or_else(|| fail("invalid_feature", format!("{name} needs three values.")))?;
    if a.len() != 3 {
        return Err(fail(
            "invalid_feature",
            format!("{name} needs three values."),
        ));
    }
    Ok([
        number(&a[0], name, false)?,
        number(&a[1], name, false)?,
        number(&a[2], name, false)?,
    ])
}
fn pair(value: &Value, name: &str) -> Result<[f64; 2], SimFailure> {
    let a = value
        .as_array()
        .ok_or_else(|| fail("invalid_measurement", format!("{name} needs two values.")))?;
    if a.len() != 2 {
        return Err(fail(
            "invalid_measurement",
            format!("{name} needs two values."),
        ));
    }
    Ok([number(&a[0], name, false)?, number(&a[1], name, false)?])
}

pub fn select(sim: &SimView, feature: &Value) -> Result<Vec<usize>, SimFailure> {
    let bounds = if let Some(raw) = feature.get("box_mm") {
        let box_array = raw
            .as_array()
            .ok_or_else(|| fail("invalid_feature", "box_mm must be [[x0,y0,z0],[x1,y1,z1]]."))?;
        if box_array.len() != 2 {
            return Err(fail(
                "invalid_feature",
                "box_mm must be [[x0,y0,z0],[x1,y1,z1]].",
            ));
        }
        let lo = triplet(&box_array[0], "box")?;
        let hi = triplet(&box_array[1], "box")?;
        if (0..3).any(|i| lo[i] >= hi[i]) {
            return Err(fail(
                "invalid_feature",
                "Feature box must have positive dimensions.",
            ));
        }
        Some([lo, hi])
    } else {
        None
    };
    let object = feature.get("object");
    let with_support = feature
        .get("include_support")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut ids = Vec::new();
    for k in 0..sim.len() {
        if !(MODEL_CODES.contains(&sim.cls[k])
            || (with_support && SUPPORT_CODES.contains(&sim.cls[k])))
            || !sim.in_region(k)
        {
            continue;
        }
        if object.is_some_and(|name| name != &json!(sim.object_names[sim.object_id[k] as usize])) {
            continue;
        }
        let p = [
            (sim.x0[k] + sim.x1[k]) / 2.0,
            (sim.y0[k] + sim.y1[k]) / 2.0,
            sim.z[k] - sim.height[k] / 2.0,
        ];
        if bounds.is_some_and(|b| (0..3).any(|i| p[i] < b[0][i] || p[i] > b[1][i])) {
            continue;
        }
        ids.push(k);
    }
    Ok(ids)
}

pub fn section_extent(sim: &SimView, ids: &[usize], axis: usize) -> (f64, f64) {
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    for &k in ids {
        let (a, b) = if axis == 2 {
            let drop = sim.sag[k] + sim.droop[k];
            (sim.z[k] - sim.height[k] - drop, sim.z[k] - drop)
        } else {
            let dx = sim.x1[k] - sim.x0[k];
            let dy = sim.y1[k] - sim.y0[k];
            let norm = dx.hypot(dy).max(f64::MIN_POSITIVE);
            let half = sim.width[k] / 2.0 * (if axis == 0 { dy } else { dx }).abs() / norm;
            let (p, q, off) = if axis == 0 {
                (sim.x0[k], sim.x1[k], sim.off_x[k])
            } else {
                (sim.y0[k], sim.y1[k], sim.off_y[k])
            };
            (p.min(q) + off - half, p.max(q) + off + half)
        };
        low = low.min(a);
        high = high.max(b);
    }
    (low, high)
}

pub fn opening(sim: &SimView, ids: &[usize], feature: &Value) -> Result<Option<f64>, SimFailure> {
    let centre = triplet(feature.get("at_mm").unwrap_or(&Value::Null), "at_mm")?;
    let axis = feature.get("axis").and_then(Value::as_u64).unwrap_or(0) as usize;
    if axis > 1 {
        return Err(fail(
            "invalid_feature",
            "Opening needs at_mm [x,y,z] and axis 0 or 1.",
        ));
    }
    if ids.is_empty() {
        return Ok(None);
    }
    let z = sim.z[*ids
        .iter()
        .min_by(|&&a, &&b| {
            (sim.z[a] - centre[2])
                .abs()
                .total_cmp(&(sim.z[b] - centre[2]).abs())
        })
        .unwrap()];
    let ray = centre[1 - axis];
    let mut intervals = Vec::new();
    for &k in ids {
        if (sim.z[k] - z).abs() > 1e-4 {
            continue;
        }
        let (ax, ay, bx, by) = (sim.x0[k], sim.y0[k], sim.x1[k], sim.y1[k]);
        let (dx, dy) = (bx - ax, by - ay);
        let norm = dx.hypot(dy).max(f64::MIN_POSITIVE);
        let (nx, ny) = (
            -dy / norm * sim.width[k] / 2.0,
            dx / norm * sim.width[k] / 2.0,
        );
        let poly = [
            [ax + nx, ay + ny],
            [bx + nx, by + ny],
            [bx - nx, by - ny],
            [ax - nx, ay - ny],
        ];
        let mut hits = Vec::new();
        for i in 0..4 {
            let p = poly[i];
            let q = poly[(i + 1) % 4];
            let (pa, qa) = (p[1 - axis], q[1 - axis]);
            if (qa - pa).abs() < 1e-12 {
                continue;
            }
            let fraction = (ray - pa) / (qa - pa);
            if (0.0..=1.0).contains(&fraction) {
                hits.push(p[axis] + fraction * (q[axis] - p[axis]));
            }
        }
        if !hits.is_empty() {
            intervals.push((
                hits.iter().copied().fold(f64::INFINITY, f64::min),
                hits.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ));
        }
    }
    let c = centre[axis];
    if intervals.iter().any(|&(a, b)| a <= c && c <= b) {
        return Ok(Some(0.0));
    }
    let left = intervals
        .iter()
        .filter(|&&(_, b)| b < c)
        .map(|&(_, b)| b)
        .reduce(f64::max);
    let right = intervals
        .iter()
        .filter(|&&(a, _)| a > c)
        .map(|&(a, _)| a)
        .reduce(f64::min);
    Ok(left.zip(right).map(|(a, b)| b - a))
}

pub fn evaluate(sim: &SimView, specification: Option<&Value>) -> Result<Value, SimFailure> {
    sim.validate_lengths()
        .map_err(|e| fail("invalid_simulation", e))?;
    let defaults;
    let empty = Value::Array(Vec::new());
    let features = if let Some(spec) = specification {
        if spec.is_object() {
            spec.get("features").unwrap_or(&empty)
        } else {
            spec
        }
    } else {
        &Value::Null
    };
    let features = if features.is_null() {
        let mut names: Vec<&String> = sim
            .cls
            .iter()
            .enumerate()
            .filter(|&(_k, &c)| MODEL_CODES.contains(&c))
            .map(|(k, _)| &sim.object_names[sim.object_id[k] as usize])
            .collect();
        names.sort();
        names.dedup();
        defaults=Value::Array(names.iter().enumerate().flat_map(|(i,name)| (0..3).map(move |axis|
            json!({"id":format!("object-{i}-extent-{axis}"),"specimen":name,"object":name,
                   "kind":"extent","axis":axis,"identity":if name.as_str()=="unlabelled" {"plate_extent_unassigned"} else {"slicer_object"}}))).collect());
        &defaults
    } else {
        features
    };
    let features = features.as_array().ok_or_else(|| {
        fail(
            "invalid_features",
            "Use a list of at most 256 located features.",
        )
    })?;
    if features.len() > 256 {
        return Err(fail(
            "invalid_features",
            "Use a list of at most 256 located features.",
        ));
    }
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let exp = &sim.model["material"]["expansion"];
    for f in features {
        let id = f.get("id").and_then(Value::as_str).unwrap_or("");
        let kind = f.get("kind").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() || !seen.insert(id) || !KINDS.contains(&kind) {
            return Err(fail(
                "invalid_features",
                format!("Features need distinct IDs and a supported kind: {KINDS:?}"),
            ));
        }
        let ids = select(sim, f)?;
        let axis = f.get("axis").and_then(Value::as_u64).unwrap_or(0) as usize;
        let clipped = sim.region.is_some_and(|region| {
            f.get("box_mm").and_then(Value::as_array).is_none_or(|b| {
                if b.len() != 2 {
                    return true;
                }
                (0..3).any(|i| {
                    b[0][i].as_f64().unwrap_or(f64::NEG_INFINITY) < region[0][i]
                        || b[1][i].as_f64().unwrap_or(f64::INFINITY) > region[1][i]
                })
            })
        });
        let mut value = None;
        if !ids.is_empty() {
            value = match kind {
                "extent" => {
                    if axis > 2 {
                        return Err(fail("invalid_feature", "axis must be 0, 1 or 2."));
                    }
                    let (lo, hi) = section_extent(sim, &ids, axis);
                    Some(hi - lo)
                }
                "opening" => opening(sim, &ids, f)?,
                "volume" => Some(ids.iter().map(|&k| sim.area[k] * sim.piece(k)).sum()),
                "sag" => ids
                    .iter()
                    .map(|&k| sim.sag[k] + sim.droop[k])
                    .reduce(f64::max),
                "ringing" => ids
                    .iter()
                    .map(|&k| sim.off_x[k].hypot(sim.off_y[k]))
                    .reduce(f64::max),
                "weld" => ids
                    .iter()
                    .filter_map(|&k| (sim.weld[k] >= 0.0).then_some(sim.weld[k]))
                    .reduce(f64::min),
                _ => {
                    let source = match kind {
                        "width" => &sim.width,
                        "height" => &sim.height,
                        "flow_ratio" => &sim.flow_ratio,
                        _ => unreachable!(),
                    };
                    let mut values: Vec<f64> = ids.iter().map(|&k| source[k]).collect();
                    values.sort_by(f64::total_cmp);
                    Some(values[values.len() / 2])
                }
            };
            if let Some(v) = value.as_mut()
                && (kind == "extent" || kind == "opening")
                && axis < 3
            {
                let key = ["cte_x_per_k", "cte_y_per_k", "cte_z_per_k"][axis];
                let cte = exp[key]
                    .as_f64()
                    .or_else(|| exp["cte_per_k"].as_f64())
                    .unwrap_or(0.0);
                *v *= 1.0 - cte * (sim.glass - exp["room_c"].as_f64().unwrap_or(22.0)).max(0.0);
            }
        }
        if clipped && matches!(kind, "extent" | "opening" | "volume") {
            value = None;
        }
        let unit = match kind {
            "weld" | "flow_ratio" => "1",
            "volume" => "mm3",
            _ => "mm",
        };
        let line_range = if ids.is_empty() {
            Value::Null
        } else {
            json!([
                ids.iter().map(|&k| sim.line[k]).min().unwrap(),
                ids.iter().map(|&k| sim.line[k]).max().unwrap()
            ])
        };
        rows.push(json!({"id":id,"specimen":f.get("specimen"),"kind":kind,"unit":unit,
            "value":value,"nominal":f.get("nominal"),"selector":f,"elements":ids.len(),
            "line_range":line_range,
            "status":if value.is_some(){"predicted_unvalidated"} else if clipped {"feature_truncated_by_simulation_region"} else {"unobservable_in_selected_toolpath"},
            "resolution":{"element_mm":sim.element_mm,"raster_mm":sim.raster_mm},
            "scope":"Deposited bead geometry, including section width. Opening is a directional clearance, not circular fit."}));
    }
    Ok(json!({"schema":"3dp/sim-features/1","features":rows}))
}

pub fn photo_measure(spec: &Value) -> Result<Value, SimFailure> {
    if spec["reference_source"] == "design_nominal" {
        return Err(fail(
            "circular_photo_scale",
            "A printed design dimension cannot establish its own measurement scale.",
        ));
    }
    let refs = spec["references"].as_array().cloned().unwrap_or_default();
    if refs.len() == 2 && spec["coplanar"] == true && spec["frontal"] == true {
        let points = spec["endpoints_pixel"]
            .as_array()
            .ok_or_else(|| fail("invalid_measurement", "Supply two pixel endpoints."))?;
        if points.len() != 2 {
            return Err(fail("invalid_measurement", "Supply two pixel endpoints."));
        }
        let a = pair(&refs[0]["pixel"], "reference pixel")?;
        let b = pair(&refs[1]["pixel"], "reference pixel")?;
        let c = pair(&refs[0]["mm"], "reference length")?;
        let d = pair(&refs[1]["mm"], "reference length")?;
        let reference_px = (b[0] - a[0]).hypot(b[1] - a[1]);
        let reference_mm = (d[0] - c[0]).hypot(d[1] - c[1]);
        if reference_px <= 0.0 || reference_mm <= 0.0 {
            return Err(fail(
                "invalid_argument",
                "Reference must have positive length.",
            ));
        }
        let a = pair(&points[0], "endpoint")?;
        let b = pair(&points[1], "endpoint")?;
        let distance = (b[0] - a[0]).hypot(b[1] - a[1]);
        let scale = reference_mm / reference_px;
        let sigma = number(
            spec.get("pixel_uncertainty").unwrap_or(&json!(1.0)),
            "pixel uncertainty",
            true,
        )?;
        let reference_sigma = number(
            spec.get("reference_uncertainty_mm").unwrap_or(&json!(0.0)),
            "reference uncertainty",
            false,
        )?;
        let value = distance * scale;
        let variance = 2.0 * (sigma * scale).powi(2)
            + (value / reference_px).powi(2) * 2.0 * sigma * sigma
            + (distance / reference_px * reference_sigma).powi(2);
        return Ok(
            json!({"value":value,"unit":"mm","uncertainty":variance.sqrt(),"method":"frontal_scale",
            "mm_per_pixel":scale,"reference_count":2,
            "scope":"Frontal coplanar scale only; perspective/depth and lens bias require separate assessment.",
            "reference_residual_independent":false}),
        );
    }
    if refs.len() < 4 || refs.len() > 32 || spec["coplanar"] != true {
        return Err(fail(
            "photo_geometry_unknown",
            "Planar measurement needs 4–32 coplanar reference points.",
        ));
    }
    let mut a = Vec::new();
    let mut b = Vec::new();
    for r in &refs {
        let [x, y] = pair(&r["pixel"], "pixel")?;
        let [u, v] = pair(&r["mm"], "mm")?;
        a.push(vec![x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y]);
        a.push(vec![0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y]);
        b.extend([u, v]);
    }
    let scales: Vec<f64> = (0..8)
        .map(|j| {
            a.iter()
                .map(|row| row[j] * row[j])
                .sum::<f64>()
                .sqrt()
                .max(f64::MIN_POSITIVE)
        })
        .collect();
    let aa: Vec<Vec<f64>> = a
        .iter()
        .map(|row| {
            row.iter()
                .enumerate()
                .map(|(j, &v)| v / scales[j])
                .collect()
        })
        .collect();
    let gram: Vec<Vec<f64>> = (0..8)
        .map(|i| {
            (0..8)
                .map(|j| aa.iter().map(|r| r[i] * r[j]).sum())
                .collect()
        })
        .collect();
    let rhs: Vec<f64> = (0..8)
        .map(|j| aa.iter().zip(&b).map(|(row, &v)| row[j] * v).sum())
        .collect();
    let mut h = crate::physics::numerics::solve(&gram, &rhs, 1e-10)
        .map_err(|e| SimFailure::new(e.code, e.message, e.exit_code))?;
    for (v, s) in h.iter_mut().zip(scales) {
        *v /= s;
    }
    h.push(1.0);
    let transform = |p: [f64; 2]| -> Result<[f64; 2], SimFailure> {
        let [x, y] = p;
        let den = h[6] * x + h[7] * y + 1.0;
        if den.abs() < 1e-10 {
            return Err(fail(
                "photo_projection_singular",
                "Measurement is outside a usable projection.",
            ));
        }
        Ok([
            (h[0] * x + h[1] * y + h[2]) / den,
            (h[3] * x + h[4] * y + h[5]) / den,
        ])
    };
    let points = spec["endpoints_pixel"]
        .as_array()
        .ok_or_else(|| fail("invalid_measurement", "Supply two pixel endpoints."))?;
    if points.len() != 2 {
        return Err(fail("invalid_measurement", "Supply two pixel endpoints."));
    }
    let p = [pair(&points[0], "pixel")?, pair(&points[1], "pixel")?];
    let distance = |p: [[f64; 2]; 2]| -> Result<f64, SimFailure> {
        let a = transform(p[0])?;
        let b = transform(p[1])?;
        Ok((a[0] - b[0]).hypot(a[1] - b[1]))
    };
    let value = distance(p)?;
    let sigma = number(
        spec.get("pixel_uncertainty").unwrap_or(&json!(1.0)),
        "pixel uncertainty",
        true,
    )?;
    let mut variance = 0.0;
    for i in 0..2 {
        for j in 0..2 {
            let mut q = p;
            q[i][j] += 0.01;
            variance += ((distance(q)? - value) / 0.01 * sigma).powi(2);
        }
    }
    let mut squared = 0.0;
    for r in &refs {
        let a = transform(pair(&r["pixel"], "pixel")?)?;
        let b = pair(&r["mm"], "mm")?;
        squared += (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2);
    }
    let rms = (squared / refs.len() as f64).sqrt();
    let ref_sigma = number(
        spec.get("reference_uncertainty_mm").unwrap_or(&json!(0.0)),
        "reference uncertainty",
        false,
    )?;
    if ref_sigma < 0.0 {
        return Err(fail(
            "invalid_measurement",
            "Reference uncertainty must be nonnegative.",
        ));
    }
    Ok(
        json!({"value":value,"unit":"mm","uncertainty":(variance+2.0*rms*rms+2.0*ref_sigma*ref_sigma).sqrt(),
        "homography":h,"reference_rms_mm":rms,"reference_count":refs.len(),"method":"planar_homography",
        "scope":"Only geometry in the reference plane; lens/depth bias is not included.",
        "reference_residual_independent":refs.len()>4}),
    )
}
