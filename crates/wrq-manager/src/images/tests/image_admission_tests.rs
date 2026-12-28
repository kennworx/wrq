use super::{may_build, probe_answered, reason, BuildProgress, Check, Duration};
use crate::runner_transport::RunnerFault;
use crate::{ArchiveLimits, Request, Response, Submission};
use std::{
    fs,
    io::Cursor,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Instant,
};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Phase};

include!("image_admission_tests/pool_preparation.rs");
include!("image_admission_tests/local_preparation.rs");
include!("image_admission_tests/reservation_and_build_progress.rs");
include!("image_admission_tests/named_builds.rs");
include!("image_admission_tests/workflow_alias.rs");
include!("image_admission_tests/host_fallback.rs");
