//! Host-owned checkpoint accounting, independent of the printing conductor.
use crate::simulation::SimFailure;
use std::{
    collections::HashMap,
    hash::{BuildHasher, Hash},
};

/// The host supplies capacity accounting and cancellation. Numerical objects
/// expose their retained allocations without owning the host's budget policy.
pub trait CapacityMeter {
    fn vec<T>(&mut self, value: &Vec<T>) -> Result<(), SimFailure>;
    fn map<K: Eq + Hash, V, S: BuildHasher>(
        &mut self,
        value: &HashMap<K, V, S>,
    ) -> Result<(), SimFailure>;
    fn restored_map<K: Eq + Hash, V, S: BuildHasher>(
        &mut self,
        value: &HashMap<K, V, S>,
        peak_entries: usize,
    ) -> Result<(), SimFailure>;
}
