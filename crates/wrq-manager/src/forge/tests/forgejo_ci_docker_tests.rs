//! The Forgejo CI path against a fake Forgejo API and a fake `forgejo-runner` image: the service
//! polls, places two waiting handles as CI container jobs that obey the ledger, and a repeated poll
//! or a restart starts nothing new. These run on the fake Docker; the kill of a one-job needs a real
//! one and is in [`e2e`]. Everything created is labelled and removed.
use crate::forgejo_ci_tests::{host, token_file, FakeForgejo, INSTANCE_ROUTE};
use crate::forgejo_job::{ci_job_id, ci_job_request, CiProfile};
use crate::forgejo_registration_tests::{connections, runner_json, TOKEN, UUID};
use crate::{ArchiveLimits, Request, Response, Source, Submission};
use std::{
    fs,
    io::{BufRead, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wrq_runner::{Outcome, Phase};

#[path = "forgejo_ci_e2e_tests.rs"]
mod e2e;

include!("forgejo_ci_docker_tests/fake_service.rs");
include!("forgejo_ci_docker_tests/named_registration.rs");
include!("forgejo_ci_docker_tests/placement_and_deduplication.rs");
include!("forgejo_ci_docker_tests/pool_quota_and_workflow_tools.rs");
