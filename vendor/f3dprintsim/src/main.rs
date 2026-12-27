use f3dprintsim::runner::{self, Options};
use serde_json::json;
use std::path::PathBuf;

fn run() -> Result<serde_json::Value, (i32, String)> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--help" | "-h") | None => {
            return Ok(
                json!({"usage":"f3dprintsim simulate INPUT.gcode --output NEW_DIRECTORY [--thermal field|lumped] [--ambient-c 35] [--element-mm 0.5] [--max-elements 3000000] [--allow-partial-parse] [--playback] [--timelapse unresolved|disabled] [--pa-smooth-time 0.03] [--extruder-step-s 0.0025] [--bed-c TEMPERATURE]","hotend_workbench":"f3dprintsim hotend-workbench [--port 8768] [--request SETTINGS.json | --history SEQUENCE.json]","material_patch":"f3dprintsim material-patch --request SETTINGS.json --output NEW_DIRECTORY","coupled_material":"f3dprintsim coupled-material INPUT.gcode --request SETTINGS.json --output NEW_DIRECTORY","scope":"Offline simulation only. The hotend workbench runs at a loopback URL; --request evaluates once as JSON."}),
            );
        }
        Some("hotend-workbench") => {
            let mut port = 8768_u16;
            let mut request = None;
            let mut history = None;
            while let Some(arg) = args.next() {
                let value = args.next().ok_or((2, format!("Missing value for {arg}")))?;
                match arg.as_str() {
                    "--port" => port = value.parse().map_err(|_| (2, "Invalid port.".into()))?,
                    "--request" => request = Some(value),
                    "--history" => history = Some(value),
                    _ => return Err((2, format!("Unknown option: {arg}"))),
                }
            }
            if request.is_some() && history.is_some() {
                return Err((2, "Choose --request or --history".into()));
            }
            if let Some(path) = history {
                let bytes = std::fs::read(path).map_err(|e| (2, e.to_string()))?;
                let settings = serde_json::from_slice(&bytes).map_err(|e| (2, e.to_string()))?;
                return f3dprintsim::workbench::history::evaluate(&settings).map_err(|e| (2, e));
            }
            if let Some(path) = request {
                let bytes = std::fs::read(path).map_err(|e| (2, e.to_string()))?;
                let settings = serde_json::from_slice(&bytes).map_err(|e| (2, e.to_string()))?;
                return f3dprintsim::workbench::evaluate(&settings).map_err(|e| (2, e));
            }
            f3dprintsim::workbench::server::serve(port).map_err(|e| (5, e))?;
            return Ok(json!({"stopped":true}));
        }
        Some("coupled-material") => {
            let source = args
                .next()
                .ok_or((2, "Name an input G-code file.".into()))?;
            let mut request = None;
            let mut output = None;
            while let Some(arg) = args.next() {
                let value = args.next().ok_or((2, format!("Missing value for {arg}")))?;
                match arg.as_str() {
                    "--request" => request = Some(PathBuf::from(value)),
                    "--output" => output = Some(PathBuf::from(value)),
                    _ => return Err((2, format!("Unknown option: {arg}"))),
                }
            }
            return f3dprintsim::deposited_run::run_file(
                &PathBuf::from(source),
                &request.ok_or((2, "Name a --request JSON file.".into()))?,
                &output.ok_or((2, "Name a fresh --output directory.".into()))?,
            )
            .map_err(|e| (2, e));
        }
        Some("material-patch") => {
            let mut request = None;
            let mut output = None;
            while let Some(arg) = args.next() {
                let value = args.next().ok_or((2, format!("Missing value for {arg}")))?;
                match arg.as_str() {
                    "--request" => request = Some(PathBuf::from(value)),
                    "--output" => output = Some(PathBuf::from(value)),
                    _ => return Err((2, format!("Unknown option: {arg}"))),
                }
            }
            let request = request.ok_or((2, "Name a --request JSON file.".into()))?;
            let output = output.ok_or((2, "Name a fresh --output directory.".into()))?;
            return f3dprintsim::material_run::run_file(&request, &output).map_err(|e| (2, e));
        }
        Some("simulate") => {}
        Some(other) => return Err((2, format!("Unknown command: {other}"))),
    }
    let source = args
        .next()
        .ok_or((2, "Name an input G-code file.".into()))?;
    let mut output = None;
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        if arg == "--playback" {
            options.playback = true;
            continue;
        }
        if arg == "--allow-partial-parse" {
            options.allow_partial_parse = true;
            continue;
        }
        let value = args.next().ok_or((2, format!("Missing value for {arg}")))?;
        match arg.as_str() {
            "--output" => output = Some(PathBuf::from(value)),
            "--thermal" => options.thermal = value,
            "--timelapse" => options.timelapse = value,
            "--pa-smooth-time" => {
                options.pa_smooth_time_s = Some(
                    value
                        .parse()
                        .map_err(|_| (2, "Invalid PA smoothing time.".into()))?,
                )
            }
            "--extruder-step-s" => {
                options.extruder_max_step_s = value
                    .parse()
                    .map_err(|_| (2, "Invalid extruder integration step.".into()))?
            }
            "--bed-c" => {
                options.bed_c = Some(
                    value
                        .parse()
                        .map_err(|_| (2, "Invalid hypothetical bed temperature.".into()))?,
                )
            }
            "--ambient-c" => {
                options.ambient_c = value
                    .parse()
                    .map_err(|_| (2, "Invalid ambient temperature.".into()))?
            }
            "--element-mm" => {
                options.element_mm = value
                    .parse()
                    .map_err(|_| (2, "Invalid element size.".into()))?
            }
            "--max-elements" => {
                options.max_elements = value
                    .parse()
                    .map_err(|_| (2, "Invalid element budget.".into()))?
            }
            _ => return Err((2, format!("Unknown option: {arg}"))),
        }
    }
    let output = output.ok_or((2, "Name a fresh --output directory.".into()))?;
    if output.exists() {
        return Err((5, "Output already exists; choose a new directory.".into()));
    }
    let mut prediction =
        runner::simulate(&PathBuf::from(source), &options).map_err(|e| (e.exit_code, e.message))?;
    prediction
        .write(&output)
        .map_err(|e| (e.exit_code, e.message))?;
    Ok(
        json!({"output":output,"summary":prediction.report["summary"],"warnings":prediction.report["warnings"]}),
    )
}
fn main() {
    match run() {
        Ok(value) => println!(
            "{}",
            json!({"schema":"f3dprintsim/1","ok":true,"result":value})
        ),
        Err((code, message)) => {
            println!(
                "{}",
                json!({"schema":"f3dprintsim/1","ok":false,"error":{"message":message}})
            );
            std::process::exit(code);
        }
    }
}
