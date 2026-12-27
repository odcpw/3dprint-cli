use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn files(path: &Path, out: &mut Vec<PathBuf>) {
    if path.is_file() {
        out.push(path.to_path_buf());
        return;
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            files(&entry.path(), out);
        }
    }
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(threedp_private_regressions)");
    println!("cargo:rerun-if-env-changed=THREEDP_PRIVATE_FIXTURES_ROOT");
    if std::env::var_os("THREEDP_PRIVATE_FIXTURES_ROOT").is_some() {
        println!("cargo:rustc-cfg=threedp_private_regressions");
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    // The polygon allocation bound relies on RawVec growth and stable-sort
    // scratch lifetimes in this exact std revision. Changing compiler requires
    // re-auditing that bound; a new content hash alone would not prove it valid.
    println!("cargo:rerun-if-changed=rust-toolchain.toml");
    for key in [
        "RUSTC",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_CFG_TARGET_FEATURE",
    ] {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let compiler =
        std::process::Command::new(std::env::var_os("RUSTC").expect("Cargo supplies RUSTC"))
            .arg("-vV")
            .output()
            .expect("read actual Rust compiler identity");
    assert!(
        compiler.status.success(),
        "Rust compiler identity unavailable"
    );
    let compiler = String::from_utf8(compiler.stdout).expect("Rust compiler identity is UTF-8");
    assert!(
        compiler.lines().any(|l| l == "release: 1.98.0")
            && compiler
                .lines()
                .any(|l| l == "commit-hash: 88d9e12ae178fab0fb5cc050a94da85685d449ea"),
        "FSlicer polygon allocation accounting is audited for Rust 1.98.0 (88d9e12). Use the pinned toolchain or re-audit the allocation bound before changing it. Actual compiler: {compiler}"
    );
    let target = std::env::var("TARGET").expect("Cargo supplies TARGET");
    let profile = std::env::var("PROFILE").expect("Cargo supplies PROFILE");
    let flags = std::env::var("CARGO_ENCODED_RUSTFLAGS").unwrap_or_default();
    let features = std::env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let build_identity = format!(
        "{compiler}\0target={target}\0profile={profile}\0flags={flags}\0features={features}"
    );
    let compiler_hash = Sha256::digest(build_identity.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    println!("cargo:rustc-env=THREEDP_POLYGON_COMPILER_SHA256={compiler_hash}");
    println!(
        "cargo:rustc-env=THREEDP_POLYGON_RUSTC={}",
        compiler.trim().replace('\n', " | ")
    );
    println!("cargo:rustc-env=THREEDP_POLYGON_TARGET={target}");
    let mut sources = Vec::new();
    for name in [
        "src/physics",
        "src/sim_engine",
        "src/simulation",
        "src/capture/replay.rs",
        "Cargo.lock",
    ] {
        files(&root.join(name), &mut sources);
    }
    let simulation_root = root.join("../vendor/f3dprintsim");
    for name in ["src", "Cargo.toml", "profiles/sim", "profiles/thresholds.toml"] {
        println!("cargo:rerun-if-changed={}", simulation_root.join(name).display());
        files(&simulation_root.join(name), &mut sources);
    }
    sources.sort();
    let mut digest = Sha256::new();
    for path in sources {
        let relative = path.strip_prefix(root).expect("source belongs to crate or declared sibling path");
        println!("cargo:rerun-if-changed={}", path.display());
        digest.update(relative.to_string_lossy().as_bytes());
        digest.update([0]);
        digest.update(fs::read(path).expect("source readable"));
        digest.update([0]);
    }
    let hex = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    println!("cargo:rustc-env=THREEDP_SIM_SOURCE_SHA256={hex}");

    // A local backend patch is not identified by Cargo.lock's package version.
    // Bind its compiled sources and license into every planar implementation
    // identity. Directory watches also detect newly added source modules.
    let backend = root.join("vendor/clipper2-rust");
    println!("cargo:rerun-if-changed={}", backend.join("src").display());
    let mut backend_sources = Vec::new();
    fn backend_files(path: &Path, out: &mut Vec<PathBuf>) {
        if path.is_file() {
            out.push(path.to_path_buf());
            return;
        }
        for entry in fs::read_dir(path).expect("backend source directory readable") {
            backend_files(&entry.expect("backend source entry readable").path(), out);
        }
    }
    backend_files(&backend.join("src"), &mut backend_sources);
    backend_sources.extend([backend.join("Cargo.toml"), backend.join("LICENSE")]);
    backend_sources.sort();
    let mut backend_digest = Sha256::new();
    for path in backend_sources {
        println!("cargo:rerun-if-changed={}", path.display());
        backend_digest.update(
            path.strip_prefix(&backend)
                .unwrap()
                .to_string_lossy()
                .as_bytes(),
        );
        backend_digest.update([0]);
        backend_digest.update(fs::read(path).expect("backend source readable"));
        backend_digest.update([0]);
    }
    let backend_hex = backend_digest
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    println!("cargo:rustc-env=THREEDP_POLYGON_BACKEND_SHA256={backend_hex}");
}
