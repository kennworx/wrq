use crate::{docker::Docker as _, MockEngine, MockEngineGuard, Runner, RunnerConfig};
use std::{
    fs,
    sync::{atomic::AtomicBool, Arc},
};

include!("image_sweep_tests/protection_and_fixture.rs");
include!("image_sweep_tests/image_uses_and_teardown.rs");
include!("image_sweep_tests/dangling_images.rs");
include!("image_sweep_tests/versions_and_cleanup.rs");
include!("image_sweep_tests/reservations.rs");
