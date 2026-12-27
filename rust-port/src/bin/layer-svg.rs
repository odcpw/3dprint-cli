//! `layer-svg SOURCE --out DIR`: one SVG per layer of a native package
//! directory (retained `native.gcode` + `sections.json`) or of a donor G-code
//! file through the FS02 import route. Each page shows the source section
//! outline underneath, the toolpaths coloured by role (R-rust §4.3 table) and,
//! with `--coverage`, the under/overfill cells of a 10–20 µm raster.
//! Standalone until I2 lands and it can be wired as `3dp slice-native
//! --svg-dir/--svg-layers`.
//!
//! stdout: exactly one JSON index. Exit 0 on a render, 1 on a refusal, 2 on
//! usage. A picture is a measurement; it authorises nothing.
use clap::Parser;
use std::path::PathBuf;
use threedp_rs::deposition::Limits;
use threedp_rs::native_slice::diff::{self, CoverageOptions, LiftOptions};
use threedp_rs::native_slice::svg::{self, SvgOptions};

#[derive(Parser, Debug)]
#[command(name = "layer-svg", version, about)]
struct Args {
    /// Native package directory or G-code file.
    source: PathBuf,
    /// Output directory for layer_NNNN.svg and index.json (created; files overwritten).
    #[arg(long)]
    out: PathBuf,
    /// Layers to render, e.g. `0,12,40-45`; all when omitted.
    #[arg(long)]
    layers: Option<String>,
    /// Source section outline (a retained sections.json) when the source is a
    /// G-code file in the same plate frame.
    #[arg(long)]
    sections: Option<PathBuf>,
    /// Filament diameter in mm when neither the header nor the package binds one.
    #[arg(long)]
    filament_diameter: Option<f64>,
    /// Draw the under/overfill overlay from a raster (needs an outline).
    #[arg(long)]
    coverage: bool,
    /// Raster cell in µm for --coverage (10–20 µm is the intended range).
    #[arg(long, default_value_t = diff::DEFAULT_RASTER_CELL_UM)]
    raster_um: f64,
    /// Drawing size of the longer side in px.
    #[arg(long, default_value_t = svg::TARGET_PX)]
    target_px: f64,
    #[arg(long, default_value_t = 64)]
    max_input_mib: u64,
    #[arg(long, default_value_t = 1_000_000)]
    max_lines: usize,
    #[arg(long, default_value_t = 1_000_000)]
    max_events: usize,
    #[arg(long, default_value_t = 2_000_000)]
    max_spans: usize,
}

fn run(args: &Args) -> Result<String, diff::DiffError> {
    let limits = Limits {
        max_input_bytes: args.max_input_mib.saturating_mul(1024 * 1024),
        max_lines: args.max_lines,
        max_events: args.max_events,
        max_spans: args.max_spans,
        ..Limits::default()
    };
    let lifted = diff::lift(
        &args.source,
        &LiftOptions {
            filament_diameter_mm: args.filament_diameter,
            sections: args.sections.clone(),
            limits,
        },
    )?;
    let selection = args
        .layers
        .as_deref()
        .map(diff::parse_layer_selection)
        .transpose()?;
    let index = svg::render_all(
        &lifted,
        &args.out,
        selection.as_deref(),
        &SvgOptions {
            coverage: args.coverage.then_some(CoverageOptions {
                cell_um: args.raster_um,
            }),
            target_px: args.target_px,
            ..SvgOptions::default()
        },
    )?;
    serde_json::to_string_pretty(&index).map_err(|e| diff::DiffError {
        code: "invalid_document".into(),
        message: e.to_string(),
    })
}

fn main() {
    let args = Args::parse();
    match run(&args) {
        Ok(text) => println!("{text}"),
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({"ok": false, "error": {"code": error.code, "message": error.message}})
            );
            std::process::exit(1);
        }
    }
}
