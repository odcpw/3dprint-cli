//! Causal playback capture. Sampling advances a COPY of the thermal field;
//! neither its integration schedule nor the final prediction is changed.
use crate::{
    physics::bead,
    sim_engine::{
        engine::Engine,
        process::{Kind, TimedMove},
    },
    simulation::SimFailure,
};
use serde_json::{Value, json};
use std::{fs, path::Path};

#[derive(Default)]
pub struct Recording {
    pub beads: Vec<[f64; 20]>,
    pub moves: Vec<Value>,
    pub frames: Vec<Value>,
    pub samples: Vec<f32>,
    last_frame_s: f64,
    thermal_events: Vec<f64>,
    last_boundary: Option<(Option<f64>, f64)>,
}
impl Recording {
    pub fn motion(&mut self, timed: &TimedMove, engine: &Engine, first: usize) {
        let m = &timed.move_data;
        let move_index = self.moves.len();
        let phases: Vec<_> = timed
            .profile
            .as_ref()
            .map(|p| {
                p.phases
                    .iter()
                    .map(|p| [p.seconds, p.entry_mm_s, p.exit_mm_s, p.distance_mm])
                    .collect()
            })
            .unwrap_or_default();
        self.moves.push(
            json!({"start_s":timed.started_s,"duration_s":timed.duration_s,
            "start":m.start,"end":m.end,"line":m.line,"kind":m.kind,"role":m.role,
            "length_mm":m.length_mm,"phases":phases,"macro":m.macro_name}),
        );
        let v = &engine.view;
        for k in first..v.len() {
            self.thermal_events.push(v.t[k]);
            let start = m.start.unwrap_or([v.x0[k], v.y0[k], v.z[k]]);
            let along = |x: f64, y: f64| {
                ((x - start[0]) * timed.direction[0] + (y - start[1]) * timed.direction[1])
                    / (timed.direction[0].powi(2) + timed.direction[1].powi(2)).max(1e-12)
            };
            let at = |d: f64| {
                timed.started_s
                    + timed
                        .profile
                        .as_ref()
                        .map(|p| p.time_at(d.clamp(0., p.length_mm)))
                        .unwrap_or(0.)
            };
            let begin = at(along(v.x0[k], v.y0[k]));
            let end = at(along(v.x1[k], v.y1[k]));
            // No final sintering fill, width correction or final sag in birth geometry.
            let profile = bead::profile(v.width0[k], v.height[k], 0., 0., None, 6);
            let scale = v.area[k] / bead::polygon_area(&profile).max(1e-12);
            self.beads.push([
                v.x0[k] + v.off_x[k],
                v.y0[k] + v.off_y[k],
                v.x1[k] + v.off_x[k],
                v.y1[k] + v.off_y[k],
                v.z[k] - v.height[k] / 2.,
                v.width0[k],
                v.height[k],
                scale,
                begin,
                end,
                v.t[k],
                v.melt_c[k],
                v.line[k] as f64,
                v.cls[k] as f64,
                move_index as f64,
                v.support[k],
                v.flow_ratio[k],
                v.area[k],
                v.x0[k],
                v.y0[k],
            ]);
        }
    }
    pub fn due(&self, time: f64) -> bool {
        self.frames.is_empty() || time - self.last_frame_s >= 1.0
    }
    pub fn capture(&mut self, engine: &mut Engine, time: f64) -> Result<(), SimFailure> {
        self.capture_boundary(engine, time, None)
    }
    fn capture_boundary(
        &mut self,
        engine: &mut Engine,
        time: f64,
        boundary: Option<&TimedMove>,
    ) -> Result<(), SimFailure> {
        if self
            .frames
            .last()
            .is_some_and(|f| f["time_s"].as_f64() == Some(time))
        {
            return Ok(());
        }
        if self.samples.len().saturating_add(engine.view.len() * 2) > 64 * 1024 * 1024 {
            return Err(SimFailure::new(
                "playback_budget",
                "Thermal history exceeds 256 MiB. Use coarser path elements or a shorter input.",
                2,
            ));
        }
        let mut field = engine.field.clone();
        if let Some(f) = &mut field {
            if let Some(timed) = boundary {
                f.set_boundary(
                    timed.started_s,
                    None,
                    timed
                        .move_data
                        .bed_c
                        .map(|t| crate::runner::commanded_bed_boundary(t, engine.ambient_c))
                        .or(engine.bed_c),
                    Some(timed.move_data.fan[0]),
                )
                .map_err(|e| SimFailure::new("playback_thermal", e, 4))?;
            }
            f.finish(time, 0.)
                .map_err(|e| SimFailure::new("playback_thermal", e, 4))?;
        }
        let drops = engine.playback_drops(time);
        let offset = self.samples.len();
        let v = &engine.view;
        for k in 0..v.len() {
            let temperature = if let Some(f) = &field {
                f.probe(
                    (v.x0[k] + v.x1[k]) / 2.,
                    (v.y0[k] + v.y1[k]) / 2.,
                    v.z[k] - v.height[k] / 2.,
                )
                .unwrap_or(f64::NAN)
            } else {
                v.ambient_at_deposition[k]
                    + engine.trajectories[k].theta_at((time - v.t[k]).max(0.))
            };
            self.samples.extend([temperature as f32, drops[k]]);
        }
        let previous = self
            .frames
            .last()
            .and_then(|f| f["time_s"].as_f64())
            .unwrap_or(0.);
        let event = self.thermal_events.partition_point(|t| *t <= previous);
        let first_heat_input = self
            .thermal_events
            .get(event)
            .copied()
            .filter(|t| *t <= time);
        self.frames
            .push(json!({"time_s":time,"count":v.len(),"offset":offset,
            "first_heat_input_s":first_heat_input}));
        self.last_frame_s = time;
        if self.frames.len() % 100 == 0 {
            eprintln!(
                "playback: {time:.1} known seconds, {} beads, {} thermal frames",
                v.len(),
                self.frames.len()
            );
        }
        Ok(())
    }
    pub fn before_move(
        &mut self,
        engine: &mut Engine,
        timed: &TimedMove,
    ) -> Result<(), SimFailure> {
        let boundary = (
            timed.move_data.bed_c.or(engine.bed_c),
            timed.move_data.fan[0],
        );
        if self.last_boundary != Some(boundary) {
            self.thermal_events.push(timed.started_s);
            self.last_boundary = Some(boundary);
        }
        // A long travel/dwell has no new distributed material. Sample its cooling
        // without letting a later move's deposition or fan boundary leak backwards.
        if matches!(timed.move_data.kind, Kind::Travel | Kind::Dwell) {
            let mut time = (self.last_frame_s + 1.).max(timed.started_s);
            while time < timed.started_s + timed.duration_s {
                self.capture_boundary(engine, time, Some(timed))?;
                time += 1.;
            }
        }
        Ok(())
    }
    pub fn finish(&mut self, engine: &mut Engine, end: f64) -> Result<(), SimFailure> {
        self.capture(engine, end)?;
        for delay in [0.5, 1., 2., 5., 10., 20., 45., 90., 120., 240.] {
            self.capture(engine, end + delay)?;
        }
        Ok(())
    }
    pub fn metadata(&self, report: &Value) -> Value {
        let max_gap = self
            .frames
            .windows(2)
            .map(|f| f[1]["time_s"].as_f64().unwrap() - f[0]["time_s"].as_f64().unwrap())
            .fold(0., f64::max);
        json!({"schema":"f3dprintsim/playback/1","source":report["source"],"model":report["model"],
            "timing":report["timing"],"numerics":report["numerics"],"thermal_mode":report["numerics"]["thermal_mode"],
            "bead_fields":["x0","y0","x1","y1","center_z","width0","height","area_scale","begin_s","end_s","deposit_s","melt_c","line","class","move","support","flow_ratio","area_mm2","nominal_x0","nominal_y0"],
            "beads":self.beads,"moves":self.moves,"frames":self.frames,"max_frame_gap_s":max_gap,
            "temperature_reconstruction":"linear_heat_input_gated",
            "samples":{"path":"playback.bin","format":"little-endian f32 pairs: temperature C, live strand drop mm; NaN means no thermal cell at probe","count":self.samples.len()},
            "scope":"Recorded growing deposition; acceleration-aware commanded head motion. Temperature is continuously reconstructed between recorded field states, not solved per browser frame. A rising interval starts no earlier than its first new deposition or boundary event; finer thermal sampling is still needed to resolve local reheating peaks. New beads cool from their recorded birth temperature to their first sample. Reduced strand sag is held at recorded states and uses only completed chains. Section geometry conserves delivered area but does not replay sintering, bulk remelting/collapse, local overhang deformation, ironing redistribution, strings or blobs. A hot bed changes heat transfer but cannot yet produce a bulk melt shape. Head body is schematic; nominal nozzle is 0.4 mm. Temperatures are bead-centre cell estimates, including merged deep cells, not infrared surface measurements. Heater targets are ideal boundaries floored at ambient, with no bed inertia. A fixed bed override, when present in the prediction settings, applies through the cooling tail."})
    }
    pub fn write(&self, directory: &Path, report: &Value) -> Result<(), SimFailure> {
        use std::io::Write;
        let write = || -> std::io::Result<()> {
            fs::write(
                directory.join("playback.json"),
                serde_json::to_vec(&self.metadata(report)).unwrap(),
            )?;
            let mut file =
                std::io::BufWriter::new(fs::File::create(directory.join("playback.bin"))?);
            for value in &self.samples {
                file.write_all(&value.to_le_bytes())?;
            }
            file.flush()
        };
        write().map_err(|e| SimFailure::new("playback_write", e.to_string(), 4))
    }
}
