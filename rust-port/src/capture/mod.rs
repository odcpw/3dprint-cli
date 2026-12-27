//! Immutable print observations and passive recorder journals.

pub mod agent;
pub mod journal;
pub mod learning;
pub mod native;
pub mod native_cli;
pub mod replay;
pub mod store;
pub mod study_bridge;
pub mod transport;

use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct CaptureError {
    pub code: String,
    pub message: String,
    pub exit: i32,
}

impl CaptureError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, exit: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit,
        }
    }
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CaptureError {}

pub type Result<T> = std::result::Result<T, CaptureError>;

pub(crate) fn io_error(err: std::io::Error) -> CaptureError {
    CaptureError::new("capture_io_failed", err.to_string(), 4)
}

#[derive(Debug, Default, Clone)]
pub struct CaptureOptions {
    pub root: PathBuf,
    pub source: Option<PathBuf>,
    pub context: Option<PathBuf>,
    pub assets: Vec<PathBuf>,
    pub prediction: Option<PathBuf>,
    pub run: Option<String>,
    pub specimen: Option<String>,
    pub stage: Option<String>,
    pub view: Option<String>,
    pub note: String,
    pub files: Vec<PathBuf>,
    pub input: Option<String>,
    pub output: Option<PathBuf>,
    pub candidate: Option<PathBuf>,
    pub host: Option<String>,
    pub printer: Option<String>,
    pub camera_origin: Option<String>,
    pub cooldown: Option<f64>,
    pub camera_interval: Option<f64>,
    pub min_free_gb: Option<f64>,
    pub motion_trace: bool,
    pub model: Option<String>,
    pub region: Option<String>,
    pub thermal: Option<String>,
}

impl CaptureOptions {
    fn path<'a>(&'a self, value: &'a Option<PathBuf>, name: &str) -> Result<&'a Path> {
        value
            .as_deref()
            .ok_or_else(|| CaptureError::new("missing_input", format!("Provide {name}."), 2))
    }

    fn str_value<'a>(&'a self, value: &'a Option<String>, name: &str) -> Result<&'a str> {
        value
            .as_deref()
            .ok_or_else(|| CaptureError::new("missing_input", format!("Provide {name}."), 2))
    }
}

/// Implements the archive actions; live recording and simulation actions are
/// integrated separately so a caller cannot accidentally treat an unsupported
/// route as a successful capture.
pub fn execute_store(action: &str, options: &CaptureOptions) -> Result<Option<Value>> {
    use store::{Store, write};
    if action == "send" {
        return transport::send(
            options.path(&options.source, "G-code source")?,
            options.path(&options.context, "capture context")?,
            &options.assets,
            options.prediction.as_deref(),
            options.host.as_deref().ok_or_else(|| {
                CaptureError::new(
                    "missing_host",
                    "Specify --host user@hostname for the recorder.",
                    2,
                )
            })?,
        )
        .map(Some);
    }
    let store = Store::new(&options.root)?;
    let result = match action {
        "prepare" => store.prepare(
            options.path(&options.source, "G-code source")?,
            options.path(&options.context, "capture context")?,
            &options.assets,
            options.prediction.as_deref(),
        )?,
        "status" => store.status()?,
        "photo" => json!({"photos": store.attach(
            options.str_value(&options.run, "--run")?,
            options.str_value(&options.specimen, "--specimen")?,
            options.str_value(&options.stage, "--stage")?,
            options.str_value(&options.view, "--view")?,
            &options.files,
            &options.note,
        )?}),
        "observe" => store.observe(
            options.str_value(&options.run, "--run")?,
            options.str_value(&options.specimen, "--specimen")?,
            options.path(&options.source, "observation file")?,
        )?,
        "label" => store.label(
            options.str_value(&options.run, "--run")?,
            options.path(&options.source, "context file")?,
        )?,
        "bind" => store.bind(
            options.str_value(&options.run, "--run")?,
            options.str_value(&options.input, "--input")?,
        )?,
        "verify" => store.verify_run(options.str_value(&options.run, "--run")?)?,
        "compare" => learning::compare(
            &store,
            options.str_value(&options.run, "--run")?,
            options.candidate.as_deref(),
        )?,
        "fit" => learning::fit(&store, options.str_value(&options.run, "--run")?)?,
        "measure" => study_bridge::measure(
            &store,
            options.str_value(&options.run, "--run")?,
            options.str_value(&options.specimen, "--specimen")?,
            options.path(&options.source, "measurement plan")?,
        )?,
        "replay" => replay::replay(
            &store,
            options.str_value(&options.run, "--run")?,
            options.path(&options.output, "--output")?,
            options.model.as_deref(),
            options.region.as_deref(),
            options.thermal.as_deref().unwrap_or("field"),
        )?,
        "learn" => study_bridge::learn(
            &store,
            options.path(&options.source, "study settings")?,
            options.path(&options.output, "--output")?,
        )?,
        "dataset" => {
            let output = options.path(&options.output, "--output")?;
            if output.exists() {
                return Err(CaptureError::new(
                    "output_exists",
                    "Choose a fresh dataset output path.",
                    5,
                ));
            }
            let data = store.dataset()?;
            let count = data["rows"].as_array().map_or(0, Vec::len);
            write(output, &data)?;
            json!({"output": output.canonicalize().map_err(io_error)?.to_string_lossy(), "observations": count})
        }
        _ => return Ok(None),
    };
    Ok(Some(result))
}
