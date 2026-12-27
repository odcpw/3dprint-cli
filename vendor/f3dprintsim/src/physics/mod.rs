//! Native reduced order print physics. Distances are millimetres unless named otherwise;
//! the conservative material-patch kernel uses SI throughout.

pub mod bead;
pub mod extruder;
pub mod heat_column;
pub mod hotend;
pub mod layered_patch;
pub mod material;
pub mod material_patch;
pub mod maturity;
pub mod mechanics;
pub mod motion;
pub mod numerics;
pub mod pressure_advance;
pub mod release;
pub mod rheology;
pub mod thermal;
