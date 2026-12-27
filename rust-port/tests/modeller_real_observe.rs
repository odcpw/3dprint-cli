#[cfg(all(feature = "model-render", threedp_private_regressions))]
mod private_regressions {
    include!(concat!(env!("THREEDP_PRIVATE_FIXTURES_ROOT"), "/rust-port/tests/modeller_real_observe-overlay.rs"));
}
