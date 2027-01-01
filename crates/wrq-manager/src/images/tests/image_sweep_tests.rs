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
fn idle_runner_observes_launcher_window_before_first_sweep() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut sweep = ImageSweep::default();
    let ready = Duration::from_secs(60);
    assert_eq!(sweep.next_in(&runner, ready / 2, ready), ready / 2);
    assert_eq!(sweep.next_in(&runner, ready, ready), Duration::ZERO);
    sweep.last_sweep = Some(UnixMillis::from_millis(100));
    assert_eq!(
        sweep.sweep_in(UnixMillis::from_millis(1080), Duration::from_secs(1)),
        Duration::from_millis(20)
    );
}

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
