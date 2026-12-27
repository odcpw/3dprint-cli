pub fn machine(model: &Value) -> MotionMachine {
    let m = &model["machine"];
    let macros = m["macro_seconds"]
        .as_object()
        .map(|v| {
            v.iter()
                .filter_map(|(k, v)| v.as_f64().map(|f| (k.clone(), f)))
                .collect()
        })
        .unwrap_or_default();
    MotionMachine {
        square_corner_velocity_mm_s: number(m, &["square_corner_velocity_mm_s"], 5.0),
        default_accel_mm_s2: number(m, &["default_accel_mm_s2"], 5000.0),
        max_accel_mm_s2: m["max_accel_mm_s2"].as_f64(),
        max_velocity_mm_s: m["max_velocity_mm_s"].as_f64(),
        minimum_cruise_ratio: number(m, &["minimum_cruise_ratio"], 0.0),
        macro_seconds: macros,
    }
}
// Commanded targets remain model boundary assumptions, not observations. Both
// prospective input routes update the existing thermal field at ordered move
// boundaries. Replay continues to use its measured apply_observed boundary.
pub fn commanded_bed_boundary(target_c: f64, ambient_c: f64) -> f64 {
    // A heater command cannot actively refrigerate the plate. S0 is OFF, not a
    // measured 0 C plate. Until bed inertia is modelled, ambient is an explicit
    // fast-cooling boundary assumption, not a prediction of plate temperature.
    if target_c <= 0.0 {
        ambient_c
    } else {
        target_c.max(ambient_c)
    }
}

pub fn advance_commanded(sim: &mut Engine, item: &process::TimedMove) -> Result<(), SimFailure> {
    // Waits/barriers also carry ordered tool state. Engine normally updates it
    // in motion handling, after its dwell early return.
    if matches!(
        item.move_data.kind,
        process::Kind::Dwell | process::Kind::Barrier
    ) && item.move_data.tool.is_some()
    {
        sim.tool = item.move_data.tool;
    }
    if item.move_data.kind == process::Kind::Dwell && item.move_data.start.is_some() {
        sim.position = item.move_data.start;
    }
    if item.move_data.kind == process::Kind::Barrier
        && item.move_data.macro_name.is_some()
        && item.move_data.start.is_none()
    {
        sim.position = None; // an unresolved macro must not ooze at a fabricated old position
    }
    if let Some(bed) = item.move_data.bed_c {
        sim.bed_c = Some(commanded_bed_boundary(bed, sim.ambient_c));
    }
    if let Some(field) = sim.field.as_mut() {
        field
            .set_boundary(item.started_s, None, sim.bed_c, Some(item.move_data.fan[0]))
            .map_err(|e| fail("thermal_engine", e, 4))?;
    }
    sim.move_one(item)
}
