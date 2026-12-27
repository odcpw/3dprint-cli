//! Bounded build123d coupon generator boundary; the geometry engine remains external.

use crate::machine::MachineContext;
use crate::repository;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub struct CouponOptions {
    pub out_dir: PathBuf,
    pub with_hex: bool,
    pub no_step: bool,
    pub no_plate: bool,
    pub only: String,
    pub tolerance: f64,
    pub interpreter: Option<PathBuf>,
    pub timeout: f64,
}
#[derive(Debug)]
pub struct CouponFailure {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
    pub payload: Option<Value>,
}
fn fail(
    code: &'static str,
    message: impl Into<String>,
    exit_code: i32,
    payload: Option<Value>,
) -> CouponFailure {
    CouponFailure {
        code,
        message: message.into(),
        exit_code,
        payload,
    }
}

pub fn generate(options: &CouponOptions) -> Result<Value, CouponFailure> {
    if !options.timeout.is_finite()
        || options.timeout <= 0.0
        || !options.tolerance.is_finite()
        || options.tolerance <= 0.0
    {
        return Err(fail(
            "invalid_arguments",
            "--timeout and --tolerance must be finite positive values",
            2,
            None,
        ));
    }
    let root = repository::root().map_err(|e| fail(e.code, e.message, e.exit_code, None))?;
    let shared = std::env::var_os("THREEDP_SHARED")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("plugin/skills/_shared"));
    let script = shared.join("scripts/coupon_plate.py");
    if !script.is_file() {
        return Err(fail(
            "missing_file",
            format!("The coupon generator is missing: {}", script.display()),
            3,
            None,
        ));
    }
    let interpreter = options
        .interpreter
        .clone()
        .or_else(|| std::env::var_os("THREEDP_BUILD123D_PYTHON").map(PathBuf::from))
        .or_else(|| {
            MachineContext::from_process(&root)
                .resolve("interpreters", "cad", None, false)
                .ok()
                .flatten()
        })
        .ok_or_else(|| fail(
            "environment_unavailable",
            "Configure a CAD Python interpreter containing build123d, or pass --interpreter.",
            3,
            None,
        ))?;
    if !interpreter.is_file() {
        return Err(fail(
            "environment_unavailable",
            format!(
                "No interpreter at {}. The coupons require build123d in the CAD venv.",
                interpreter.display()
            ),
            3,
            None,
        ));
    }
    let mut argv = vec![
        interpreter.display().to_string(),
        script.display().to_string(),
        "--out-dir".to_owned(),
        options.out_dir.display().to_string(),
    ];
    if options.with_hex {
        argv.push("--with-hex".to_owned());
    }
    if options.no_step {
        argv.push("--no-step".to_owned());
    }
    if options.no_plate {
        argv.push("--no-plate".to_owned());
    }
    if !options.only.is_empty() {
        argv.push("--only".to_owned());
        argv.push(options.only.clone());
    }
    argv.push("--tolerance".to_owned());
    argv.push(options.tolerance.to_string());
    let base = std::env::temp_dir().join(format!("3dp-rs-qa-coupon-{}", uuid::Uuid::new_v4()));
    let stdout = base.with_extension("out");
    let stderr = base.with_extension("err");
    let result = (|| {
        let out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stdout)
            .map_err(|e| fail("os_error", e.to_string(), 4, None))?;
        let err = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stderr)
            .map_err(|e| fail("os_error", e.to_string(), 4, None))?;
        let mut child = Command::new(&interpreter)
            .args(&argv[1..])
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .map_err(|e| fail("environment_unavailable", e.to_string(), 3, None))?;
        let deadline = Instant::now() + Duration::from_secs_f64(options.timeout);
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| fail("engine_failed", e.to_string(), 4, None))?
            {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(
                    "engine_timeout",
                    format!(
                        "coupon_plate.py did not finish within {} s.",
                        options.timeout
                    ),
                    4,
                    None,
                ));
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        let stderr_text = fs::read_to_string(&stderr)
            .map_err(|e| fail("engine_failed", e.to_string(), 4, None))?;
        if !stderr_text.is_empty() {
            eprint!("{stderr_text}");
            if !stderr_text.ends_with('\n') {
                eprintln!();
            }
        }
        let stdout_text = fs::read_to_string(&stdout)
            .map_err(|e| fail("engine_failed", e.to_string(), 4, None))?;
        let code = status.code().unwrap_or(4);
        let engine =
            json!({"interpreter":interpreter,"script":script,"exit_code":code,"argv":argv});
        let child: Value = serde_json::from_str(&stdout_text).map_err(|_| {
            fail(
                "engine_output_unreadable",
                format!(
                    "coupon_plate.py returned non-JSON stdout: {}",
                    stdout_text.chars().take(400).collect::<String>()
                ),
                4,
                Some(json!({"engine":engine})),
            )
        })?;
        if code != 0 {
            let exit = match code {
                2 => 2,
                3 => 3,
                _ => 4,
            };
            let category = match code {
                2 => "invalid_arguments",
                3 => "environment_unavailable",
                _ => "engine_failed",
            };
            return Err(fail(
                category,
                child["message"]
                    .as_str()
                    .unwrap_or("coupon_plate.py failed"),
                exit,
                Some(json!({"engine":engine})),
            ));
        }
        let mut files = Vec::new();
        let mut names = Vec::new();
        if let Some(coupons) = child["coupons"].as_object() {
            for (name, coupon) in coupons {
                names.push(name.clone());
                if let Some(items) = coupon["files"].as_object() {
                    for item in items.values() {
                        if let Some(path) = item["path"].as_str() {
                            files.push(path.to_owned());
                        }
                    }
                }
            }
        }
        files.sort();
        names.sort();
        let out_dir = options
            .out_dir
            .canonicalize()
            .unwrap_or_else(|_| options.out_dir.clone());
        Ok(
            json!({"out_dir":out_dir,"coupons":names,"files":files,"compensation_baked_in":child["compensation_baked_in"],"manifest":child,"engine":engine}),
        )
    })();
    let _ = fs::remove_file(stdout);
    let _ = fs::remove_file(stderr);
    result
}
