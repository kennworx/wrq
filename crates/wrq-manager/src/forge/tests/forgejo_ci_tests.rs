use crate::forgejo::WaitingJob;
use crate::forgejo_ci::{poll_all, prepare, CiPoller, FORGET_AFTER_MS};
use crate::forgejo_job::{ci_job_id, ci_job_request, CiProfile};
use crate::forgejo_registration::Registration;
use crate::forgejo_registration_tests::{connections, runner_json, TOKEN};
use crate::{Manager, SqliteStore};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use wrq_core::{ForgejoScope, HostConfig, JobId, UnixMillis};
use wrq_runner::Phase;

const HOST: &str =
    "[cpus]\ngeneral = [0,1,2,3]\ntla = []\n[memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n";

pub(crate) fn host(api_url: &str, token_file: &str, config_dir: &str) -> HostConfig {
    HostConfig::parse(&format!(
        "{HOST}[forges.forgejo]\nkind = 'forgejo'\napi_url = {api_url:?}\nrepositories = [\"owner/repo\"]\n\
         token_file = {token_file:?}\nconfig_dir = {config_dir:?}\nimage = \"runner:1\"\n\
         registration_file = {token_file:?}\npoll_interval = '1s'\n"
    ))
    .unwrap()
}

fn open(root: &Path, config: HostConfig) -> Manager<SqliteStore> {
    Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config,
        120_000,
    )
    .unwrap()
}

pub(crate) fn waiting(handles: &[&str]) -> Vec<(String, WaitingJob)> {
    handles
        .iter()
        .map(|handle| {
            (
                "owner/repo".to_owned(),
                WaitingJob {
                    handle: (*handle).to_owned(),
                    labels: vec![],
                    repo_id: 0,
                    run_id: 0,
                    name: String::new(),
                    head_sha: None,
                    metadata: None,
                },
            )
        })
        .collect()
}

fn root() -> tempfile::TempDir {
    tempfile::tempdir_in("../../tmp").unwrap()
}

fn fixture_instant(ms: u64) -> tokio::time::Instant {
    static BASE: OnceLock<tokio::time::Instant> = OnceLock::new();
    *BASE.get_or_init(wrq_runner::clock::instant) + Duration::from_millis(ms)
}

fn poll_at(poller: &mut CiPoller, coordinator: &mut Manager<SqliteStore>, ms: u64) {
    poller.step(
        coordinator,
        UnixMillis::from_millis(ms),
        fixture_instant(ms),
    );
}

fn resolve_at(poller: &mut CiPoller, coordinator: &mut Manager<SqliteStore>, ms: u64) {
    poller.resolve_step(
        coordinator,
        UnixMillis::from_millis(ms),
        fixture_instant(ms),
    );
}

include!("forgejo_ci_tests/poll_persistence_and_logs.rs");
include!("forgejo_ci_tests/metadata_resolution.rs");
include!("forgejo_ci_tests/metadata_cache_and_retry.rs");
include!("forgejo_ci_tests/placement_and_namespaces.rs");
include!("forgejo_ci_tests/withdrawal_and_poll_faults.rs");
include!("forgejo_ci_tests/pool_placement.rs");
include!("forgejo_ci_tests/private_config.rs");
include!("forgejo_ci_tests/fake_api.rs");
include!("forgejo_ci_tests/conclusions_and_restart.rs");
include!("forgejo_ci_tests/poll_scopes_and_lifecycle.rs");
#[path = "forgejo_ci_tests/webhook.rs"]
mod webhook;
