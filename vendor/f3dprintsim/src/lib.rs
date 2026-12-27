//! Physical print simulation. No slicer, printer connection or physical actions.
pub mod inspection;
pub mod deposited_material;
pub mod deposited_run;
pub mod material_run;
pub mod memory;
pub mod physics;
pub mod playback;
pub mod runner;
pub mod sim_engine;
pub mod simulation;
pub mod workbench;

pub const PHYSICS_SCOPE_JSON: &str = include_str!("sim_engine/physics_scope.json");
