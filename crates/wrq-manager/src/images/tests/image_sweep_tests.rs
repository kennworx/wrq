use super::ImageSweep;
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
