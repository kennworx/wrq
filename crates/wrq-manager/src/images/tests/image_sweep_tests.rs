use super::{ImageSweep, UnixMillis};
use crate::{base_prune_tests::delay_call, fixtures, Request, Response, Store as _};
use std::{
    fs,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::net::UnixStream,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use wrq_runner::MockEngine;
use wrq_runner::{Runner, RunnerConfig};

include!("image_sweep_tests/reload_and_removal_proof.rs");
include!("image_sweep_tests/prepared_images_and_teardown.rs");
include!("image_sweep_tests/policy_and_service.rs");

#[test]
fn sweep_interval_preserves_rollback_and_saturated_milliseconds() {
    let at = UnixMillis::from_millis;
    let mut sweep = ImageSweep::default();
    let huge = Duration::from_secs(u64::MAX);
    assert!(sweep.due(at(0), huge));
    sweep.last_sweep = Some(at(0));
    assert!(!sweep.due(at(u64::MAX - 1), huge));
    assert!(sweep.due(at(u64::MAX), huge));
    sweep.last_sweep = Some(at(1));
    assert!(!sweep.due(at(0), Duration::from_secs(1)));
    assert!(sweep.due(at(0), Duration::ZERO));
    assert!(!sweep.due(at(u64::MAX), huge));
}
