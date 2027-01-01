//! Durable queue, per-host placement, storage and versioned client/runner interfaces.
//! Declares domain modules and preserves the public and crate-local re-export interfaces.
#[macro_use]
#[path = "db/db_record_macros.rs"]
mod db_record_macros;

mod cluster;
mod core;
mod db;
mod ended;
mod forge;
mod images;
mod runners;
mod telemetry;
mod updates;
mod web;

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::{
    cloud_provider, deploy_hold, drain, drain_view, elastic_dry_run, elastic_reconciler,
    enrollment, gce_provider, lend_reclaim, mgr_key, openbao, peer_blob, peer_executor, peer_link,
    peer_owner, peer_queue_sync, planner_bridge, pool_config, pool_contact, pool_growth,
    pool_image_fence, pool_placement_lease, pool_reclaim, pool_service, replacement,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::{
    drain_tests, drain_view_tests, lend_reclaim_tests, openbao_tests, planner_bridge_tests,
    pool_config_tests, pool_contact_tests, pool_service_tests,
};

pub(crate) use cluster::{peer_restricted, peer_runtime};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::{
    admission_cpu, admission_memory, client_waiting, controls, fallback_pins, jobs, manager, model,
    original_selection, overload_freeze, reload, resume, service, start_confirmation, startup,
    submit,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::{
    admission_cpu_tests, admission_memory_tests, client_waiting_tests, controls_tests,
    cpu_discovery_tests, cpu_host_tests, docker_fixture_tests, fixture_tests,
    input_retention_tests, jobs_tests, latency_tests, local_admission_tests, manager_tests,
    overload_freeze_tests, poll_load_tests, privileged_tests, reload_tests, resume_tests,
    save_metrics_tests, service_tests, submit_tests, tla_series_docker_tests, tla_service_tests,
};

pub use core::cpu_discovery;

#[cfg(any(test, feature = "fixtures"))]
pub use core::fixtures;

#[cfg(all(test, target_os = "linux"))]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::memory_tests;

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::{
    archive, clickhouse_store, db_records, job_columns, postgres_store, relational, sample_store,
    split_state, state_columns, storage, store, store_history, store_metrics, upkeep_journal,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::{
    archive_tests, clickhouse_store_tests, postgres_store_tests, split_state_tests, store_tests,
};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::{
    duration_history, ended_client_list, ended_exec_list, ended_jobs, ended_list, ended_projection,
    ended_read, historical_cache, history, history_query, history_retention, level_facts,
    run_figures, stats, stats_metrics,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::{
    historical_cache_tests, historical_log_tests, history_query_tests, history_retention_tests,
    history_tests, level_facts_tests, run_figures_tests, stats_tests,
};

pub use ended::historical_log;

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::{
    forge_adapter, forge_token, forgejo_ci, forgejo_conclusion, github_launch, gitlab_launch,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::{
    forge_adapter_tests, forgejo_check_tests, forgejo_ci_docker_tests, forgejo_ci_tests,
    forgejo_job_tests, forgejo_registration_tests, forgejo_tests,
};

pub use forge::{forgejo, forgejo_check, forgejo_job, forgejo_registration, gitea, github, gitlab};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::{
    base_prune, build_log, build_retention, image_admission, image_build_stop, image_fence,
    image_retention, image_sweep, queued_image_sweep,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::{
    base_prune_tests, build_retention_service_tests, build_retention_tests, image_fence_tests,
    image_retention_tests,
};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::{
    docker_retry, runner_events, runner_image_fence, runner_iroh, runner_quic, runner_service,
    runner_transport, runner_usage, runner_usage_read,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::{
    runner_input_retention_tests, runner_quic_tests, runner_service_tests, runner_use_tests,
};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::{
    allocation_recorder, allocation_snapshot, live_readings, meter, paused_report, progress,
    progress_runs, thread_cpu, usage, usage_profile,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::{
    allocation_snapshot_tests, meter_tests, progress_runs_tests, progress_tests,
    usage_profile_tests, usage_tests,
};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::{
    autoupdate, fleet_restart, handover, switch, switch_check, switch_guard, update, update_apply,
    update_check, update_startup, update_status, version_build, version_build_service,
    version_history, version_inventory,
};

pub(crate) use updates::github_release;

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::{
    switch_check_tests, switch_guard_tests, switch_tests, version_build_tests,
    version_history_tests,
};

#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::{
    allocation_tests, download_tests, fixture_server_tests, http_attempt_log_tests, http_tests,
    http_tls_cache_tests, http_tls_tests, http_views_tests,
};

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::{
    auth, download, http, http_adapter, http_attempt_log, http_figures, http_logs, http_replay,
    http_route_costs, http_tls_cache, http_usage_profile, http_views, mcp, replay_http,
    replay_index, replay_listener,
};

#[cfg(any(test, feature = "fixtures"))]
pub use web::fixture_server;

pub use web::http_tls;

#[cfg(test)]
#[path = "core/tests/memory_e2e_tests.rs"]
mod e2e_memory_tests;
#[allow(
    dead_code,
    reason = "the historical log route is wired in the next step"
)]
pub use split_state::split_state;
pub use update_apply::{
    settle_apply_before_launch, settle_apply_startup_failure, settle_manual_rollback, PreparedApply,
};

pub use archive::{
    canonical_git_mode, hash_source_manifest, normalize_sha256_digest, store_archive,
    store_archive_bytes_with_receipt, store_archive_with_receipt, ArchiveLimits, StoredArchive,
};
pub use clickhouse_store::{ClickHouseClient, ClickHouseConfig, CLICKHOUSE_SCHEMA_SQL};
pub use cloud_provider::{CloudInstance, CloudInstanceStatus, CloudProvider};
pub use drain_view::{DrainJob, DrainView};
pub use elastic_reconciler::{
    ElasticReconcileEvent, ElasticReconciler, DEFAULT_RECONCILE_INTERVAL_MS,
};
pub use ended_jobs::{EndedJobFilter, EndedJobSummary};
pub use enrollment::{
    ElasticHostPhase, EnrolledHost, EnrolledHosts, EnrollmentAuthority, EnrollmentVerifier,
    GceJwtVerifier, VerifiedInstance, GOOGLE_JWKS_URL,
};
pub use fallback_pins::{
    fallback_pins_require_support, FallbackDecision, FallbackHistory, FallbackPins,
    STARTUP_FALLBACK_FILE,
};
pub use gce_provider::{GceProvider, DEFAULT_GCE_API_BASE, DEFAULT_TOKEN_URI};
pub use handover::{
    check_version_layout, version_directory, volume_version_name, Handover, HANDOVER_PENDING,
    HANDOVER_ROLLBACK, HANDOVER_SUPPORTED,
};
pub use history::{RunEntry, RunKey};
pub use history_query::{Reference, RunList, RunQuery, RunSeries, RunView};
pub use history_retention::{HistoryDisk, HistoryUse, StoredRun};
pub use http_views::outcome_counted as outcome_name;
pub use iroh::EndpointAddr as IrohEndpointAddr;
pub use iroh_base::{EndpointId as IrohEndpointId, SecretKey as IrohSecretKey};
pub use jobs::Jobs;
pub use manager::Manager;
pub use model::ForgeSource as ForgejoSource;
pub use model::ManagerCredential;
pub use model::{
    Admitted, AttemptStatus, CiHandle, ClientWaiting, ForgeSource, Job, JobReference, Progress,
    Request, ResourceSample, Response, Resume, Source, State, Submission, Workers,
};
pub use openbao::{fetch_kv2_from_env, OpenBaoClient, OpenBaoSpec};
pub use peer_blob::{
    parse_sha256_digest, sha256_bytes, sha256_file, AuthorizedBlob, PeerBlobHeader, PeerBlobKind,
    PeerBlobLimits, PeerBlobRefusal, PeerBlobRegistry, PeerBlobRequest, PeerBlobStore,
    VerifiedBlob, DEFAULT_MAX_PEER_ARCHIVE_BYTES, DEFAULT_MAX_PEER_LOG_BYTES, PEER_BLOB_ALPN,
};
pub use peer_executor::{
    select_steal_candidate, select_steal_candidate_for_sandbox, DefinitiveRefusal,
    ExecutorAttemptRecord, PeerExecutorState, RetainedCompletion, StealCandidate, StealPlaceholder,
    StealPlaceholderStage, MAX_PEER_GRANT_AHEAD_MS, PEER_CLOCK_STOP_BOUND_MS,
};
pub use peer_link::{
    PeerHandler, PeerLink, PeerRpcReply, PeerRpcRequest, PEER_ALPN, PEER_CALL_FAILED,
    PEER_MAX_RPC_BYTES,
};
pub use peer_owner::{
    accept_peer_complete, settle_stolen_job_on_owner, ActivePeerAttempt, ClaimableJobMeta,
    OwnerJobSyncPhase, OwnerJobSyncRecord, OwnerRenewalAction, PeerCheckpointPin, PeerOwnerState,
    TimedOutPeerAttempt, PEER_RENEW_INTERVAL_MS, PEER_TAKE_BACK_GRACE_MS,
};
pub use peer_queue_sync::{
    canonical_project_display, opaque_entry_id, OwnerQueueCandidate, PeerQueueCache,
    PeerQueuePublisher, PeerQueueSyncConfig, ReadOnlyPeerHandler,
    DEFAULT_MAX_STEAL_FAILURES_PER_PEER, DEFAULT_PEER_AFTER_SECS, DEFAULT_PEER_QUEUE_STALE_SECS,
};
pub use peer_restricted::{
    validate_restricted_offer, CheckedRestrictedJob, CheckedScratchMount, PeerIntakeMode,
    RestrictedIntakePolicy, RestrictedRefusal, MAX_RESTRICTED_ARGS, MAX_RESTRICTED_COMPOSE_BYTES,
    MAX_RESTRICTED_ENV_VARS, MAX_RESTRICTED_STRING_LEN, MAX_RESTRICTED_VOLUMES,
};
pub use peer_runtime::{PeerRuntime, PeerRuntimeConfig, PeerRuntimeEntry};
pub use planner_bridge::{
    ordered_waiting_ids, plan_state, snapshot_machine_from_ledger, snapshot_machines,
    snapshot_waiting,
};
pub use pool_config::{
    host_policy, load_configured_pool, load_mgr_secret_key, load_pool, load_runner_secret_key,
    mgr_id, ConfiguredPool, ElasticGroupConfig, IrohRelayConfig, Peer, ProvisioningStrategy,
    SpillDestination, StealConfig,
};
pub use pool_service::{
    serve_pool, serve_pool_with_options, serve_pool_with_quic, IrohPoolOptions, QuicPoolOptions,
};
pub use postgres_store::{
    PgExecutor, PgParam, PgWireClient, PostgresConfig, PostgresStore, POSTGRES_SCHEMA_SQL,
};
pub use queued_image_sweep::QueuedImageSweep;
pub use reload::Reload;
pub use runner_events::{
    ManagerTelemetryAckV1, RunnerEventLog, RunnerTelemetryBatchV1, SequencedTelemetryV1,
    TelemetryPayloadV1, MAX_BUFFERED_EVENTS,
};
pub use runner_iroh::IrohRunnerClient;
pub use runner_quic::{
    ConnectedRunner, Hello, ManagerCommandV1, ManagerMsg, QuicRunnerClient, QuicRunnerHub,
    RunnerEventV1, RunnerMsg, Welcome, ALPN as RUNNER_QUIC_ALPN, CAP_EXEC_V1, CAP_TELEMETRY_V1,
    PROTOCOL_VERSION as RUNNER_QUIC_PROTOCOL_VERSION,
};
pub use runner_service::{
    serve_runner, serve_runner_with_quic, IrohRunnerOptions, QuicRunnerOptions,
};
pub use runner_transport::Remote as RunnerExec;
pub use service::{proxy, serve, ServiceShutdown};
pub use startup::{startup_fallback_committed, Startup};
pub use store::{SqliteStore, Store};
pub use switch::{binary_of, built_version, running_version, Switch};
pub use switch_check::{check_line, launcher_facts, Facts, LEDGER_SCHEMA};
pub use switch_guard::ready_interval;
pub use thread_cpu::{CpuTime, ThreadCpu, ThreadCpuReport};
pub use usage::{own as own_usage, OwnUsage};
pub use version_build::{VersionBuild, VersionBuildQueue, VersionBuilder};
pub use version_history::{finish_candidate, AppliedOutcome, Trigger, VersionRecord};
pub use version_inventory::{prune_candidates, RunnerVersion, LAUNCHER_PROTOCOL, LAUNCHER_VERSION};
