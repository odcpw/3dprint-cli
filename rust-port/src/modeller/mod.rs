//! Agent-driven native model authoring. Initial import is deliberately separate from qualification.
pub mod cli;
pub mod document;
pub mod import;
pub mod mesh;
pub mod observe;
pub mod store;

pub mod camera;
pub mod check;
pub mod intersection;
pub mod observation;
pub mod pick;
#[cfg(feature = "model-render")]
pub mod render;
pub mod requests;
pub mod section;
pub mod section_view;
pub mod spatial;

pub mod feature;
pub mod operations;
pub mod select;
pub mod select_store;
pub mod selection_requests;
pub mod selection_view;
pub mod transaction;
pub mod transaction_budget;
pub mod transaction_store;

pub mod measure;
pub mod measure_profiles;
pub mod measure_requests;
pub mod fragile_run;

pub mod adapters;
pub mod intent;
pub mod intent_store;

pub mod cut_candidate;
pub mod lineage;
pub mod lineage_store;
pub mod repair_candidate;
pub mod repair_run;

pub mod cut_semantics;

pub mod construct_candidate;
pub mod construct_worker;

pub mod feedback;

pub mod prepare;

pub mod text;

pub mod view_export;
