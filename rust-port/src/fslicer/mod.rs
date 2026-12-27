//! FSlicer: the native Rust slicer and manufacturing planner (FS02-FS24).
//!
//! On hold since 2026-09-30; state, branches and how to resume are in
//! `README.md`. The manufacturing-request contract (FS01,
//! `crate::manufacturing`) stays at the crate root because FModeller and
//! `3dp slice-plan` share it. Every module here is re-exported at its former
//! crate-root path (`crate::walls`, `crate::native_slice`, ...), so the CLI,
//! the readiness/gate code and FModeller compile unchanged.

// Lets `super::<crate-root item>` paths inside these modules keep resolving.
#[allow(unused_imports)]
use crate::*;

pub mod deposition;
pub mod fill;
pub mod lowering;
pub mod native_foundation;
pub mod native_placement;
pub mod native_plate;
pub mod native_schedule;
pub mod native_slice;
pub mod native_support;
pub mod optimization;
pub mod planar;
pub mod walls;
