#![allow(clippy::unwrap_used, reason = "test fixture failures should panic")]

use super::*;
use std::{sync::mpsc, thread, time::SystemTime};

include!("image_build_tests/generation_stopping.rs");
include!("image_build_tests/engine_preparation.rs");
include!("image_build_tests/request_identity.rs");
include!("image_build_tests/retention.rs");
