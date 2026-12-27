//! `slice-diff A B --by layer`: per-layer role areas, path counts, bead
//! length, extruded mm³ and (when computable) over/underfill % between two
//! deposition sources, plus a whole-object summary. A and B are native package
//! directories (retained `native.gcode` + `sections.json`) or donor G-code
//! files; both go through the FS02 import route. Standalone until I2 lands and
//! it can be wired as a `3dp` verb.
//!
//! stdout: exactly one JSON document (or a text table with `--table`).
//! Exit 0 on a report (identical or not), 1 on a refusal, 2 on usage.
//! The report is a measurement; it authorises nothing.
use clap::Parser;
use std::path::PathBuf;
use threedp_rs::deposition::Limits;
use threedp_rs::native_slice::diff::{self, CoverageOptions, DiffOptions, LiftOptions};

#[derive(Parser, Debug)]
#[command(name = "slice-diff", version, about)]
struct Args {
    /// Native package directory or G-code file (A).
    a: PathBuf,
    /// Native package directory or G-code file (B).
    b: PathBuf,
    /// Comparison granularity; only `layer` exists.
    #[arg(long, default_value = "layer")]
    by: String,
    /// Filament diameter in mm for both sides when neither the G-code header
    /// nor the package binds one.
    #[arg(long)]
    filament_diameter: Option<f64>,
    /// Source section outline (a retained sections.json) for A, when A is a
    /// G-code file in the same plate frame.
    #[arg(long)]
    sections_a: Option<PathBuf>,
    /// Same for B.
    #[arg(long)]
    sections_b: Option<PathBuf>,
    /// Compute over/underfill % on a raster where an outline exists.
    #[arg(long)]
    coverage: bool,
    /// Raster cell in µm for --coverage (10–20 µm is the intended range).
    #[arg(long, default_value_t = diff::DEFAULT_RASTER_CELL_UM)]
    raster_um: f64,
    /// Number of ranked worst layers to list.
    #[arg(long, default_value_t = 10)]
    worst: usize,
    /// Print a plain-text table instead of JSON.
    #[arg(long)]
    table: bool,
    /// Input byte budget in MiB per G-code file (hard cap 1024).
    #[arg(long, default_value_t = 64)]
    max_input_mib: u64,
    /// Line, event and span budgets (hard caps 5e6 / 5e6 / 1e7).
    #[arg(long, default_value_t = 1_000_000)]
    max_lines: usize,
    #[arg(long, default_value_t = 1_000_000)]
    max_events: usize,
    #[arg(long, default_value_t = 2_000_000)]
    max_spans: usize,
}

fn run(args: &Args) -> Result<String, diff::DiffError> {
    if args.by != "layer" {
        return Err(diff::DiffError {
            code: "invalid_argument".into(),
            message: format!("--by {} is not supported; only --by layer exists", args.by),
        });
    }
    let limits = Limits {
        max_input_bytes: args.max_input_mib.saturating_mul(1024 * 1024),
        max_lines: args.max_lines,
        max_events: args.max_events,
        max_spans: args.max_spans,
        ..Limits::default()
    };
    let lift = |path: &PathBuf, sections: &Option<PathBuf>| {
        diff::lift(
            path,
            &LiftOptions {
                filament_diameter_mm: args.filament_diameter,
                sections: sections.clone(),
                limits: limits.clone(),
            },
        )
    };
    let a = lift(&args.a, &args.sections_a)?;
    let b = lift(&args.b, &args.sections_b)?;
    let report = diff::diff(
        &a,
        &b,
        &DiffOptions {
            coverage: args.coverage.then_some(CoverageOptions {
                cell_um: args.raster_um,
            }),
            worst: args.worst,
        },
    )?;
    if args.table {
        Ok(diff::table(&report))
    } else {
        serde_json::to_string_pretty(&report).map_err(|e| diff::DiffError {
            code: "invalid_document".into(),
            message: e.to_string(),
        })
    }
}

fn main() {
    let args = Args::parse();
    match run(&args) {
        Ok(text) => {
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
        }
        Err(error) => {
            println!(
                "{}",
                serde_json::json!({"ok": false, "error": {"code": error.code, "message": error.message}})
            );
            std::process::exit(1);
        }
    }
}
