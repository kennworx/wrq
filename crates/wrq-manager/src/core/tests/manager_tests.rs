use crate::{Manager, Request, Source, SqliteStore, Store, Submission};
use wrq_runner::{Outcome, Phase};

include!("manager_tests/image_requests.rs");
include!("manager_tests/foreground_leases.rs");
include!("manager_tests/targeted_commits.rs");
include!("manager_tests/client_contracts.rs");
include!("manager_tests/submission.rs");
include!("manager_tests/model_protocol.rs");
include!("manager_tests/list_snapshots.rs");
include!("manager_tests/retention.rs");
include!("manager_tests/run_figures.rs");
include!("manager_tests/settlement.rs");
include!("manager_tests/input_and_cache.rs");
