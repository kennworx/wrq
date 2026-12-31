use crate::forgejo::{one_job_config, Reach};
use crate::forgejo_job::{ci_job_request, CiProfile, CiRequestError, CONFIG_TARGET, DATA_DIR};
use std::path::Path;
use std::time::Duration;
use wrq_core::{ForgejoConfig, HostConfig, JobId, JobKind, JobRequest, Ledger};

include!("ci_labels.rs");
include!("forgejo_job_tests/profiles_and_requests.rs");
include!("forgejo_job_tests/compose_and_registration.rs");
include!("forgejo_job_tests/network_and_ca.rs");
