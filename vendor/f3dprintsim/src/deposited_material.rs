//! Conservative transfer of an actual thermal-field snapshot to supported film.
//!
//! The growing field stores delivered material as `fraction * dz * XY area`.
//! Its fractions are mass weights, not bounded volume-of-fluid occupancies:
//! overlapping roads can make them greater than one. The adapter compacts each
//! contiguous, bed-supported source column in its material-volume coordinate,
//! then redistributes its actual enthalpy into equal-volume depth cells. This is
//! an explicit equivalent-film homogenization of the field, not a reconstruction
//! of road voids or an invented film underneath dry material. The unchanged raw
//! source slabs and the change from nominal to equivalent height are retained.

use crate::physics::thermal::{Base, Column, Field};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MAX_CELLS: usize = 1_048_576;
const CLOCK_TOLERANCE_S: f64 = 1e-8;
const Z_TOLERANCE_MM: f64 = 1e-8;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TransferGrid {
    /// Lower-left corner of the rectangular crop, in source machine coordinates.
    pub origin_mm: [f64; 2],
    pub nx: usize,
    pub ny: usize,
    pub dx_mm: f64,
    pub dy_mm: f64,
    pub vertical_cells: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct SourceColumn {
    pub key: [i32; 2],
    pub overlap_area_mm2: f64,
    pub base: String,
    pub time_s: f64,
    pub last_deposit_s: f64,
    pub zl_mm: Vec<f64>,
    pub zh_mm: Vec<f64>,
    pub fraction: Vec<f64>,
    pub temperature_c: Vec<f64>,
    pub contact: Vec<f64>,
    pub gap_resistance_m2_k_w: Vec<f64>,
    pub nominal_height_mm: f64,
    pub equivalent_height_mm: f64,
}

#[derive(Clone, Debug)]
pub struct TransferredMaterial {
    /// Row-major XY, in metres above the source bed.
    pub heights_m: Vec<f64>,
    /// Column-major, bottom-to-top temperatures from conserved specific enthalpy.
    pub layer_temperatures_c: Vec<f64>,
    pub receipt: Value,
    /// Actual source slabs, before compaction or XY/depth remapping.
    pub source_columns: Vec<SourceColumn>,
}

#[derive(Clone, Copy)]
struct Slab {
    bottom_mm: f64,
    top_mm: f64,
    /// Material volume per millimetre of compacted height, in mm2.
    area_mm2: f64,
    specific_enthalpy_j_kg: f64,
}

fn overlap(a0: f64, a1: f64, b0: f64, b1: f64) -> f64 {
    (a1.min(b1) - a0.max(b0)).max(0.0)
}

fn validate_grid(grid: &TransferGrid, cell_mm: f64) -> Result<([i32; 2], [i32; 2]), String> {
    let n = grid
        .nx
        .checked_mul(grid.ny)
        .ok_or("transfer grid overflow")?;
    let count = n
        .checked_mul(grid.vertical_cells)
        .ok_or("transfer depth grid overflow")?;
    if grid.nx == 0
        || grid.ny == 0
        || !(1..=256).contains(&grid.vertical_cells)
        || count > MAX_CELLS
        || grid.origin_mm.iter().any(|x| !x.is_finite())
        || !grid.dx_mm.is_finite()
        || !grid.dy_mm.is_finite()
        || grid.dx_mm <= 0.0
        || grid.dy_mm <= 0.0
        || !cell_mm.is_finite()
        || cell_mm <= 0.0
    {
        return Err("transfer requires finite positive dimensions, 1..256 depth cells and at most 1048576 total cells".into());
    }
    let end = [
        grid.origin_mm[0] + grid.nx as f64 * grid.dx_mm,
        grid.origin_mm[1] + grid.ny as f64 * grid.dy_mm,
    ];
    let mut lo = [0; 2];
    let mut hi = [0; 2];
    for axis in 0..2 {
        let first = (grid.origin_mm[axis] / cell_mm).floor();
        let last = (end[axis] / cell_mm).ceil() - 1.0;
        if !end[axis].is_finite()
            || end[axis] <= grid.origin_mm[axis]
            || first < i32::MIN as f64
            || last > i32::MAX as f64
            || last < first
        {
            return Err("transfer crop exceeds the source field coordinate domain".into());
        }
        lo[axis] = first as i32;
        hi[axis] = last as i32;
    }
    let columns = (hi[0] as i64 - lo[0] as i64 + 1)
        .checked_mul(hi[1] as i64 - lo[1] as i64 + 1)
        .ok_or("source crop dimensions overflow")?;
    if columns > MAX_CELLS as i64 {
        return Err("transfer crop intersects more than 1048576 source columns".into());
    }
    Ok((lo, hi))
}

fn validate_column(field: &Field, c: &Column, time_s: f64, key: (i32, i32)) -> Result<(), String> {
    let n = c.zl.len();
    if n == 0
        || [
            c.zh.len(),
            c.fraction.len(),
            c.temp_c.len(),
            c.contact.len(),
            c.gap_resistance.len(),
        ]
        .iter()
        .any(|&len| len != n)
        || c.base != Some(Base::Bed)
        || !c.time_s.is_finite()
        || (c.time_s - time_s).abs() > CLOCK_TOLERANCE_S
        || !c.last_deposit_s.is_finite()
        || c.last_deposit_s > time_s + CLOCK_TOLERANCE_S
    {
        return Err(format!(
            "source column {key:?} must be bed-supported and synchronized to the causal snapshot"
        ));
    }
    let bed = field.config.first_bottom_mm;
    if !bed.is_finite() || (c.zl[0] - bed).abs() > Z_TOLERANCE_MM {
        return Err(format!("source column {key:?} has air below its material"));
    }
    for i in 0..n {
        if !c.zl[i].is_finite()
            || !c.zh[i].is_finite()
            || c.zh[i] <= c.zl[i]
            || !c.fraction[i].is_finite()
            // Field::mass_kg floors smaller values. Refuse that unrepresented
            // extra mass rather than reproducing or silently discarding it.
            || c.fraction[i] < 1e-3
            || !c.temp_c[i].is_finite()
            || !(-50.0..=500.0).contains(&c.temp_c[i])
            || !field.mat.enthalpy(c.temp_c[i]).is_finite()
            || (i > 0
                && ((c.zl[i] - c.zh[i - 1]).abs() > Z_TOLERANCE_MM
                    || !c.contact[i].is_finite()
                    || !c.gap_resistance[i].is_finite()
                    || c.contact[i] < 1.0 - 1e-8
                    || c.gap_resistance[i].abs() > 1e-12))
        {
            return Err(format!(
                "source column {key:?} has a gap, invalid layer, or unresolved mass-floor fraction"
            ));
        }
    }
    Ok(())
}

/// Import a synchronized copy of the growing field at one completed move.
///
/// The caller must advance that copy to `time_s` before calling; this adapter
/// neither advances the clock nor interpolates toward a future solver state.
/// Every native XY tile intersecting the crop must contain contiguous material
/// touching the bed. Partial XY intersections use exact rectangle overlap.
pub fn transfer_field(
    field: &Field,
    time_s: f64,
    grid: &TransferGrid,
) -> Result<TransferredMaterial, String> {
    let (lo, hi) = validate_grid(grid, field.config.cell_mm)?;
    if !time_s.is_finite()
        || time_s < 0.0
        || !field.props.density_kg_m3.is_finite()
        || field.props.density_kg_m3 <= 0.0
    {
        return Err(
            "transfer needs a finite nonnegative snapshot time and positive source density".into(),
        );
    }
    let cell = field.config.cell_mm;
    let end = [
        grid.origin_mm[0] + grid.nx as f64 * grid.dx_mm,
        grid.origin_mm[1] + grid.ny as f64 * grid.dy_mm,
    ];
    let mut source_columns = Vec::new();
    let mut slabs: Vec<Vec<Slab>> = vec![Vec::new(); grid.nx * grid.ny];
    let mut source_volume_mm3 = 0.0;
    let mut source_energy_j = 0.0;
    let mut fraction_min = f64::INFINITY;
    let mut fraction_max = f64::NEG_INFINITY;
    let mut max_compaction_mm: f64 = 0.0;
    let mut clipped_columns = 0usize;
    let density = field.props.density_kg_m3;

    // Deterministic source ordering, independent of HashMap iteration.
    for sy in lo[1]..=hi[1] {
        for sx in lo[0]..=hi[0] {
            let x0 = sx as f64 * cell;
            let y0 = sy as f64 * cell;
            let area = overlap(x0, x0 + cell, grid.origin_mm[0], end[0])
                * overlap(y0, y0 + cell, grid.origin_mm[1], end[1]);
            if area == 0.0 {
                continue;
            }
            let key = (sx, sy);
            let c = field.cols.get(&key).ok_or_else(|| {
                format!("dry source tile {key:?} intersects the crop; no base film is added")
            })?;
            validate_column(field, c, time_s, key)?;
            if area < cell * cell * (1.0 - 1e-12) {
                clipped_columns += 1;
            }
            let equivalent_height: f64 =
                c.zl.iter()
                    .enumerate()
                    .map(|(i, &z)| (c.zh[i] - z) * c.fraction[i])
                    .sum();
            let nominal_height = c.zh[c.zh.len() - 1] - field.config.first_bottom_mm;
            max_compaction_mm = max_compaction_mm.max((nominal_height - equivalent_height).abs());
            source_columns.push(SourceColumn {
                key: [sx, sy],
                overlap_area_mm2: area,
                base: "bed".into(),
                time_s: c.time_s,
                last_deposit_s: c.last_deposit_s,
                zl_mm: c.zl.clone(),
                zh_mm: c.zh.clone(),
                fraction: c.fraction.clone(),
                temperature_c: c.temp_c.clone(),
                contact: c.contact.clone(),
                gap_resistance_m2_k_w: c.gap_resistance.clone(),
                nominal_height_mm: nominal_height,
                equivalent_height_mm: equivalent_height,
            });
            for i in 0..c.zl.len() {
                let volume = area * (c.zh[i] - c.zl[i]) * c.fraction[i];
                source_volume_mm3 += volume;
                source_energy_j += density * volume * 1e-9 * field.mat.enthalpy(c.temp_c[i]);
                fraction_min = fraction_min.min(c.fraction[i]);
                fraction_max = fraction_max.max(c.fraction[i]);
            }
            let tx0 = (((x0.max(grid.origin_mm[0]) - grid.origin_mm[0]) / grid.dx_mm).floor()
                as usize)
                .min(grid.nx - 1);
            let tx1 = ((((x0 + cell).min(end[0]) - grid.origin_mm[0]) / grid.dx_mm).ceil()
                as usize)
                .min(grid.nx);
            let ty0 = (((y0.max(grid.origin_mm[1]) - grid.origin_mm[1]) / grid.dy_mm).floor()
                as usize)
                .min(grid.ny - 1);
            let ty1 = ((((y0 + cell).min(end[1]) - grid.origin_mm[1]) / grid.dy_mm).ceil()
                as usize)
                .min(grid.ny);
            for ty in ty0..ty1 {
                for tx in tx0..tx1 {
                    let target_x = grid.origin_mm[0] + tx as f64 * grid.dx_mm;
                    let target_y = grid.origin_mm[1] + ty as f64 * grid.dy_mm;
                    let share_area = overlap(x0, x0 + cell, target_x, target_x + grid.dx_mm)
                        * overlap(y0, y0 + cell, target_y, target_y + grid.dy_mm);
                    if share_area == 0.0 {
                        continue;
                    }
                    let target = &mut slabs[ty * grid.nx + tx];
                    let mut bottom = 0.0;
                    for i in 0..c.zl.len() {
                        let top = bottom + (c.zh[i] - c.zl[i]) * c.fraction[i];
                        target.push(Slab {
                            bottom_mm: bottom,
                            top_mm: top,
                            area_mm2: share_area,
                            specific_enthalpy_j_kg: field.mat.enthalpy(c.temp_c[i]),
                        });
                        bottom = top;
                    }
                }
            }
        }
    }
    let mut heights_m = Vec::with_capacity(slabs.len());
    let mut layer_temperatures_c = Vec::with_capacity(slabs.len() * grid.vertical_cells);
    let mut target_volume_mm3 = 0.0;
    let mut target_energy_j = 0.0;
    for cell_slabs in &slabs {
        let volume: f64 = cell_slabs
            .iter()
            .map(|s| s.area_mm2 * (s.top_mm - s.bottom_mm))
            .sum();
        if !volume.is_finite() || volume <= 0.0 {
            return Err("transfer produced a dry or nonfinite target cell".into());
        }
        heights_m.push(volume / (grid.dx_mm * grid.dy_mm) * 1e-3);
        target_volume_mm3 += volume;
        let energies = depth_enthalpies(cell_slabs, grid.vertical_cells, volume)?;
        for h in energies {
            let temp = field.mat.temperature_of_enthalpy(h);
            if !temp.is_finite() || !(-50.0..=500.0).contains(&temp) {
                return Err("conservative depth transfer produced an invalid temperature".into());
            }
            layer_temperatures_c.push(temp);
            target_energy_j +=
                density * volume * 1e-9 / grid.vertical_cells as f64 * field.mat.enthalpy(temp);
        }
    }
    if (target_volume_mm3 - source_volume_mm3).abs() > 1e-10 * source_volume_mm3.abs().max(1e-12)
        || (target_energy_j - source_energy_j).abs() > 1e-10 * source_energy_j.abs().max(1e-12)
    {
        return Err("conservative transfer exceeded its volume or enthalpy roundoff budget".into());
    }
    // Raw source-field inventory is separate from the selected crop. This is a
    // diagnostic copy, not removal from or a second heat source in the engine.
    let mut whole_columns: Vec<_> = field.cols.iter().collect();
    whole_columns.sort_by_key(|(key, _)| **key);
    if whole_columns.iter().any(|(_, c)| {
        c.zh.len() != c.zl.len() || c.fraction.len() != c.zl.len() || c.temp_c.len() != c.zl.len()
    }) {
        return Err("source field inventory has inconsistent layer arrays".into());
    }
    let (whole_volume, whole_energy): (f64, f64) =
        whole_columns.iter().fold((0.0, 0.0), |(v, h), (_, c)| {
            (0..c.zl.len()).fold((v, h), |(v, h), i| {
                let dv = cell * cell * (c.zh[i] - c.zl[i]) * c.fraction[i];
                (
                    v + dv,
                    h + density * dv * 1e-9 * field.mat.enthalpy(c.temp_c[i]),
                )
            })
        });
    let receipt = json!({
        "schema": "f3dprintsim/deposited-material-transfer/1",
        "snapshot_time_s": time_s, "grid": grid, "source_cell_mm": cell,
        "density_kg_m3": density,
        "source_bed_z_mm": field.config.first_bottom_mm,
        "source_column_count": source_columns.len(), "partially_clipped_source_columns": clipped_columns,
        "source_volume_mm3": source_volume_mm3, "target_volume_mm3": target_volume_mm3,
        "source_thermal_energy_j": source_energy_j, "target_thermal_energy_j": target_energy_j,
        "volume_residual_mm3": target_volume_mm3 - source_volume_mm3,
        "enthalpy_residual_j": target_energy_j - source_energy_j,
        "whole_field_volume_mm3": whole_volume, "outside_crop_volume_mm3": whole_volume - source_volume_mm3,
        "whole_field_thermal_energy_j": whole_energy, "outside_crop_thermal_energy_j": whole_energy - source_energy_j,
        "source_fraction_min": fraction_min, "source_fraction_max": fraction_max,
        "max_nominal_to_equivalent_height_change_mm": max_compaction_mm,
        "xy_transfer": "exact source/target rectangle intersections; all intersected native tiles must contain bed-supported contiguous material",
        "depth_transfer": "source-column cumulative material-volume compaction, then equal-volume depth bins ordered by compacted physical height; piecewise-constant source enthalpy is conserved",
        "scope": "Conservative equivalent-film homogenization of actual deposited thermal mass, not void-resolved road geometry. Source fractions are mass weights and may exceed one. No dry tile, base film, future heat, fresh thermal reset or density change is introduced. Raw source slabs are retained. The crop is a separate diagnostic branch; it is not fed back into later G-code deposition. Closed lateral walls exclude outside-crop exchange and exposed-side cooling."
    });
    Ok(TransferredMaterial {
        heights_m,
        layer_temperatures_c,
        receipt,
        source_columns,
    })
}

/// Integrate the source enthalpy over equal-material-volume depth bins. Breaks
/// occur at actual source slab interfaces, preserving an existing hot/cold depth
/// ordering even when fractions differ and neighbouring columns are unequal.
fn depth_enthalpies(slabs: &[Slab], nz: usize, total_volume: f64) -> Result<Vec<f64>, String> {
    let mut breaks: Vec<f64> = slabs.iter().flat_map(|s| [s.bottom_mm, s.top_mm]).collect();
    breaks.sort_by(f64::total_cmp);
    breaks.dedup();
    let bin_volume = total_volume / nz as f64;
    let mut energies = vec![0.0; nz];
    let mut bin = 0;
    let mut filled = 0.0;
    for pair in breaks.windows(2) {
        let bottom = pair[0];
        let top = pair[1];
        let mut area = 0.0;
        let mut enthalpy_area = 0.0;
        for s in slabs
            .iter()
            .filter(|s| s.bottom_mm <= bottom && s.top_mm >= top)
        {
            area += s.area_mm2;
            enthalpy_area += s.area_mm2 * s.specific_enthalpy_j_kg;
        }
        if area <= 0.0 {
            continue;
        }
        let specific = enthalpy_area / area;
        let mut remaining = area * (top - bottom);
        while remaining > 0.0 {
            let take = if bin + 1 == nz {
                remaining
            } else {
                remaining.min((bin_volume - filled).max(0.0))
            };
            energies[bin] += take * specific;
            remaining -= take;
            filled += take;
            if bin + 1 < nz && filled >= bin_volume {
                bin += 1;
                filled = 0.0;
            } else if take == 0.0 {
                return Err("depth remapping failed to make progress".into());
            }
        }
    }
    if bin != nz - 1 || (filled - bin_volume).abs() > total_volume * 1e-10 {
        return Err("depth remapping did not fill the conserved volume".into());
    }
    Ok(energies.into_iter().map(|h| h / bin_volume).collect())
}
