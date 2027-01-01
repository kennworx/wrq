//! Executes admitted container jobs on the local Docker daemon. The caller serializes mutations
//! and polls active attempts regularly; no background process or client connection owns a job.

mod checking;
mod core;
mod engine;
mod images;
mod logging;
mod metrics;
mod runtime;
mod storage;

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::quint_cfg;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::quint_cfg_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::supervisor;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::supervisor_output;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::supervisor_snapshot;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::supervisor_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::supervisor_tlc_snapshot;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_estimate;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_estimate_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_expand;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_history_compare;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_history_compare_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_history_estimate;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_history_estimate_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_progress;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_progress_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_result;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_result_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_trace;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use checking::tla_trace_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::accepted;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::accepted_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::ci_control;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::ci_control_error_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::ci_control_race_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::ci_control_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::lifecycle;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::lifecycle_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::model;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::placement_expiry;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::project_name;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::project_name_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::runner;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::runner_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::ci_task_cleanup;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::compose_config;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::compose_config_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::compose_image_receipt;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::container_api_proxy;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::cpuset;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::cpuset_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::docker;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::docker_logs;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::docker_logs_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::docker_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::exit_fast_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::exit_notes;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::exit_notes_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::foreign_tools;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::foreign_tools_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::job_cpu_quota;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::oom;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::socket_client;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use engine::waiters;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::base_prune;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::dockerfile_sources;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_adopt_run_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_build;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_build_group;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_claims;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_inventory;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_prune;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_prune_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_records;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_records_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_sweep;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_use_coverage;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_use_retention;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_uses;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::job_image;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use logging::job_logs;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use logging::log_publication;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use logging::logs;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use logging::logs_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::cpu_load;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::cpu_pressure;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::observation;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::observation_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::quint_series_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::sample_pool;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::series;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::series_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::stats;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use metrics::stats_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::bounded;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::bounded_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::controls;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::identity_locks;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::instance;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::instance_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::io_runtime;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::launcher_identity_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::pause;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::pause_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::round;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runtime::thread_name;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::attempt_db;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::attempt_db_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::checkpoint;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::checkpoint_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::device_writes;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::device_writes_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::disk;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::disk_cap_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::disk_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::retention;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::retention_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::scratch_dirs;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::scratch_dirs_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::scratch_override;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::scratch_override_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::scratch_volume;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::state_archive;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::state_archive_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::state_select;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::state_volume;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use storage::volume_reservations;

pub use stats::{log_sample_copy, LiveReading};

pub use accepted::{Coverage, RetentionState, RetentionStore};
pub use attempt_db::{
    attempt_version_readonly, changed_attempts, delete_attempt_from_db, expired,
    read_attempt_readonly, save_attempt_to_db, save_attempt_with_logs_to_db,
    try_attempt_version_readonly, visit_logs_readonly, AttemptLogMeta, AttemptLogStore,
    AttemptStore, SqliteAttemptDb,
};
pub use base_prune::{
    base_image_versions, check_intake_quiescence, preview_base_images, remove_base_image_versions,
};
pub use checkpoint::Checkpoint;
pub use device_writes::DeviceWriteWindow;
pub use disk::{
    attribute, parse_block_stat, resolve_storage_path, storage_bytes, Attribution,
    CanonicalStoragePath, FilesystemMount,
};
pub use docker::sweep_reads;
pub use docker::{track_docker_progress, PROJECT_CLAIM_DOCKER_SECS};
pub use engine::container_engine::{active_engine, ContainerEngine, EngineFuture, SocketEngine};
#[cfg(feature = "test-http")]
pub use engine::container_engine::{with_engine, MockEngine, MockEngineGuard};
#[cfg(feature = "test-http")]
pub use engine::mock_socket::MockSocketServer;
pub use exit_notes::{fast_settle_decision, AttemptView, ExitNote, ExitNotes, FastSettle, Reason};
pub use image_build::{
    Build, BuildFailure, BuildInputs, BuildProgress, BuildReadiness, Builds, PreparedBase,
    PreparedImages,
};
pub use image_claims::{
    ClaimPhase, ClaimSnapshot, ClaimToken, Claims, ImageClaim, QueuedImageReservation, Removal,
};
pub use image_inventory::{
    adopt_unlabelled, image_inventory, AdoptReport, AdoptionPreview, ImageInventory,
    InventoryImage, PreviewImage,
};
pub use image_prune::{preview_images, prune_recorded, ImagePrunePreview, NeededImages};
pub use image_records::{
    expected_for_version, needed_for_versions, record_images, recorded_versions, retention_records,
    LauncherIdentity,
};
pub use image_sweep::{ImageSweepAges, SweepBuildKeys, VersionImages};
pub use image_use_coverage::{ImageUseCoverage, ImageUseScope};
pub use image_use_retention::ImageRetentionInputs;
pub use image_uses::ImageUseSource;
pub use instance::read_instance;
pub use io_runtime::{block_on_io, io_runtime};
pub use lifecycle::{HOST_RESTART, RUNNER_STOP};
pub use log_publication::{publish_log, watch_log};
pub use logs::{
    bound as bound_log, log_retained, step as parse_step, LogLine, LogPage, Step, Stream,
    CHECK_LOG_RETENTION,
};
pub use model::{
    Attempt, AttemptEnd, ContainerIdentity, ContainerMemory, EndReason, FreezeTime,
    HostPressureSegment, Outcome, Phase, ResourceUse, RunRequest, RunnerConfig, Signal,
    StoredAttemptEnd, StoredFreezeTime, StoredStep, WireSample, POLL_EVERY_MS,
};
pub use observation::{
    local_observation, ContainerView, Observation, ObservationHandle, ObservationThread,
};
pub use pause::{Pause, PauseKind};
pub use placement_expiry::{run_placement_expiry, PLACEMENT_SETTLEMENT_MS};
pub use retention::{classify_unreadable_attempt, UnreadableAttemptAction};
pub use round::Round;
pub use runner::{Error, Runner};
pub use runtime::clock;
#[cfg(feature = "test-http")]
pub use runtime::test_http;
pub use scratch_dirs::ScratchDirs;
pub use scratch_override::scratch_override;
pub use series::{Fact as RunnerFact, Record as LevelRecord, Resources as LevelResources};
pub use storage::snapshot_db;
#[cfg(feature = "test-fixture")]
pub use supervisor::exec_with_tlc_interval;
pub use supervisor::{engine_command, exec, ExecFacts, ExecRequest, QuintPrepare, Recovery};
#[cfg(feature = "test-fixture")]
pub use supervisor_snapshot::publish_test_snapshot;
pub use thread_name::spawn_named;
pub use tla_estimate::{
    estimate_levels, estimate_tla, Confidence, Estimate, Sample as LevelSample, Withheld,
    MIN_LEVELS,
};
pub use tla_expand::{expand_quint, expand_tla, TlaExpansion};
pub use tla_history_compare::{compare_with_history, Previous, RunComparison};
pub use tla_history_estimate::{
    estimate_from_history, EarlierRun, FromRuns, HistoryEstimate, NoHistoryEstimate, Spread,
};
pub use tla_progress::{progress_tla, TlaProgress};
pub use tla_result::{settle_tla, Counts, Probe, TlaFacts, TLA_PARSE_ERROR_EXIT};
pub use tla_trace::{
    detect_optimization_reduced, format_tla_summary_text, format_tla_trace_text,
    parse_tla_parse_error, parse_tla_trace, parse_tla_violation, summarize_tla_log, TlaSummary,
    TlaSummaryCounts, TlaTrace, TlaViolation, TraceLasso, TraceState,
};
