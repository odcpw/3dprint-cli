//! Rust conductor and repository-owned 3dp behavior.
//!
//! The `3dp` launcher runs this crate's binary. Blender, KiCad, slicers and
//! remote generation services remain external engines.

pub mod assurance;
mod private_output;
pub mod board;
pub mod brief;
pub mod cad_record;
pub mod capability;
pub mod capture;
pub mod colour;
pub mod comparison;
pub mod construction_material;
pub mod cost;
pub mod decision;
pub mod doc_selftest;
pub mod docs_authorisation;
pub mod docs_brief;
pub mod docs_cad;
pub mod docs_examples;
pub mod docs_gcode;
pub mod docs_input;
pub mod docs_machine;
pub mod docs_other;
pub mod docs_slice;
pub mod doctor;
pub mod doctor_fix;
pub mod engine;
pub mod engineered_slice;
pub mod envelope;
pub mod evidence;
pub mod foundation;
pub mod gate_authorise;
pub mod gate_derive;
pub mod gate_machine;
pub mod gate_render;
pub mod fal;
pub mod geometry;
pub mod r#import;
pub mod jobs;
pub mod machine;
pub mod manufacturing;
pub mod modeller;
pub mod operating;
pub mod package;
pub mod package_build;
pub mod path_view;
pub use f3dprintsim::physics;
pub mod print_intel;
pub mod project_view;
pub mod qa_coupon;
pub mod qa_fit;
pub mod qidi_kernel;
pub mod readiness;
pub mod reference;
pub mod recipe;
pub mod repository;
pub mod review_build;
pub mod robotdocs;
pub mod scene;
pub mod sim_engine;
pub mod simulation;
pub mod skill_check;
pub mod skillcheck_native;
pub mod slice;
pub mod slice_compare;
mod slice_profiles;
pub mod spatial;
pub mod status;
pub mod support_pins;
pub mod toolpaths;
pub mod triage;
pub mod viewer;

pub mod fslicer;
pub use fslicer::{
    deposition,
    fill,
    lowering,
    native_foundation,
    native_placement,
    native_plate,
    native_schedule,
    native_slice,
    native_support,
    optimization,
    planar,
    walls,
};
