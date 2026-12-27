//! Inspect the calculated final surface. This is not a time-scrubbed final mesh:
//! final cooling, healing and deformation must not leak into earlier times.
use crate::simulation::{SimFailure, SimView};
use serde_json::{Value, json};
use std::{fs, path::Path};

pub fn targets(view: &SimView, spans: &[crate::simulation::analysis::Span]) -> Value {
    // Span.value is a risk metric: bridge sag for bridges, unsupported reach for
    // free strands. The inspector ranks actual final bead displacement instead.
    let mut targets: Vec<_> = spans
        .iter()
        .filter(|s| s.model && ["bridge_sag", "dangling_strand"].contains(&s.kind))
        .map(|s| {
            let drop = (s.first..=s.last)
                .map(|k| view.sag[k] + view.droop[k])
                .fold(0.0, f64::max);
            (s, drop)
        })
        .collect();
    targets.sort_by(|(a, ad), (b, bd)| bd.total_cmp(ad).then(a.first.cmp(&b.first)));
    json!(
        targets
            .iter()
            .take(256)
            .map(|(s, drop)| json!({
                "kind":s.kind,"first":s.first,"last":s.last,"chain":view.chains[s.first],
                "gcode_line":view.line[s.first],"z_mm":view.z[s.first],
                "chord_mm":s.chord_mm,"path_length_mm":s.length_mm,
                "deformation_mm":drop,"severity":s.severity
            }))
            .collect::<Vec<_>>()
    )
}

pub fn data(view: &SimView) -> Value {
    let (shown, core, _) = crate::simulation::mesh::mesh_selection(
        view,
        crate::simulation::mesh::Supports::Keep,
        false,
        None,
    );
    let beads: Vec<_> = shown
        .union(&core)
        .copied()
        .map(|k| {
            json!([
                k,
                view.x0[k] + view.off_x[k],
                view.y0[k] + view.off_y[k],
                view.x1[k] + view.off_x[k],
                view.y1[k] + view.off_y[k],
                view.z[k] - view.height[k] / 2. - view.sag[k] - view.droop[k],
                view.width[k],
                view.height[k],
                view.sag[k],
                view.droop[k],
                view.melt_c[k],
                view.flow_ratio[k],
                view.support[k],
                view.weld[k],
                view.line[k],
                view.t[k],
                view.cls[k],
                view.chains[k],
                view.z[k]
            ])
        })
        .collect();
    json!({
        "schema":"f3dprintsim/inspection/1",
        "state":"final_prediction",
        "scope":"Final calculated bead geometry after model cooling and deformation. Deposition temperature and time are historical values, not current surface temperature. Selecting a surface finds the nearest retained bead centreline; strings and blobs have no independent bead probe.",
        "units":"mm, seconds, degrees Celsius; flow_ratio/support/weld are dimensionless",
        "fields":["element","x0","y0","x1","y1","center_z","width","height","sag","droop","deposition_c","flow_ratio","support","weld","gcode_line","deposition_s","class","chain","nominal_top_z"],
        "support_threshold":view.limits["support_fraction_min"].as_f64().unwrap_or(0.75),
        "beads":beads,
        "machine":{
            "name":"QIDI Q2","build_mm":[270,270,256],"standard_nozzle_mm":0.4,
            "source":"https://qidi3d.com/pages/qidi-q2-techspecs",
            "scope":"Manufacturer build volume. Mesh positions come from G-code. The head shell and internal nozzle geometry are not established by these dimensions."
        }
    })
}

pub fn write(directory: &Path, view: &SimView) -> Result<(), SimFailure> {
    for (name, bytes) in [
        (
            "index.html",
            include_bytes!("../viewer/preprint.html").as_slice(),
        ),
        (
            "preprint.css",
            include_bytes!("../viewer/preprint.css").as_slice(),
        ),
        (
            "preprint-viewer.js",
            include_bytes!("../viewer/preprint-viewer.js").as_slice(),
        ),
        (
            "LICENSE.three",
            include_bytes!("../viewer/LICENSE.three").as_slice(),
        ),
    ] {
        fs::write(directory.join(name), bytes)
            .map_err(|e| SimFailure::new("inspection_write_failed", e.to_string(), 4))?;
    }
    fs::write(
        directory.join("inspection.json"),
        serde_json::to_vec(&data(view)).unwrap(),
    )
    .map_err(|e| SimFailure::new("inspection_write_failed", e.to_string(), 4))?;
    Ok(())
}
