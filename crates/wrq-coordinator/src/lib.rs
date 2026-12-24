//! Durable queue, per-host placement, storage and versioned client/runner interfaces.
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
pub(crate) use cluster::cloud_provider;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::deploy_hold;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::drain;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::drain_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::drain_view;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::drain_view_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::elastic_dry_run;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::elastic_reconciler;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::enrollment;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::gce_provider;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::lend_reclaim;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::lend_reclaim_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::mgr_key;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::openbao;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::openbao_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::peer_blob;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::peer_executor;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::peer_link;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::peer_owner;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::peer_queue_sync;
pub(crate) use cluster::peer_restricted;
pub(crate) use cluster::peer_runtime;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::planner_bridge;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::planner_bridge_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_config;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_config_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_contact;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_contact_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_growth;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_image_fence;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_placement_lease;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_reclaim;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_service;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::pool_service_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use cluster::replacement;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::admission_cpu;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::admission_cpu_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::admission_memory;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::admission_memory_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::client_waiting;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::client_waiting_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::controls;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::controls_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::coordinator;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::coordinator_tests;
pub use core::cpu_discovery;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::cpu_discovery_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::cpu_host_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::docker_fixture_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::fallback_pins;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::fixture_tests;
#[cfg(any(test, feature = "fixtures"))]
pub use core::fixtures;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::input_retention_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::jobs;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::jobs_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::latency_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::local_admission_tests;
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
pub(crate) use core::model;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::original_selection;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::overload_freeze;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::overload_freeze_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::poll_load_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::privileged_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::reload;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::reload_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::resume;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::resume_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::save_metrics_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::service;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::service_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::start_confirmation;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::startup;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::submit;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::submit_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::tla_series_docker_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use core::tla_service_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::archive;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::archive_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::clickhouse_store;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::clickhouse_store_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::postgres_store;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::postgres_store_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::sample_store;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::split_state;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::split_state_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::storage;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::store;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::store_history;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::store_metrics;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::store_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use db::upkeep_journal;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::duration_history;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::ended_client_list;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::ended_exec_list;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::ended_jobs;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::ended_list;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::ended_projection;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::ended_read;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::historical_cache;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::historical_cache_tests;
pub use ended::historical_log;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::historical_log_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::history;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::history_query;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::history_query_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::history_retention;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::history_retention_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::history_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::level_facts;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::level_facts_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::run_figures;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::run_figures_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::stats;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::stats_metrics;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use ended::stats_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forge_adapter;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forge_adapter_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forge_token;
pub use forge::forgejo;
pub use forge::forgejo_check;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_check_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_ci;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_ci_docker_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_ci_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_conclusion;
pub use forge::forgejo_job;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_job_tests;
pub use forge::forgejo_registration;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_registration_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::forgejo_tests;
pub use forge::gitea;
pub use forge::github;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::github_launch;
pub use forge::gitlab;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use forge::gitlab_launch;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::base_prune;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::base_prune_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::build_log;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::build_retention;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::build_retention_service_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::build_retention_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_admission;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_build_stop;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_fence;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_fence_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_retention;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_retention_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::image_sweep;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use images::queued_image_sweep;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::docker_retry;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_events;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_image_fence;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_input_retention_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_iroh;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_quic;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_quic_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_service;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_service_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_transport;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_usage;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_usage_read;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use runners::runner_use_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::allocation_recorder;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::allocation_snapshot;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::allocation_snapshot_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::live_readings;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::meter;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::meter_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::paused_report;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::progress;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::progress_runs;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::progress_runs_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::progress_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::thread_cpu;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::usage;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::usage_profile;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::usage_profile_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use telemetry::usage_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::autoupdate;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::fleet_restart;
pub(crate) use updates::github_release;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::handover;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::switch;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::switch_check;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::switch_check_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::switch_guard;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::switch_guard_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::switch_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::update;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::update_apply;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::update_check;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::update_startup;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::update_status;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::version_build;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::version_build_service;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::version_build_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::version_history;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::version_history_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use updates::version_inventory;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::allocation_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::auth;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::download;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::download_tests;
#[cfg(any(test, feature = "fixtures"))]
pub use web::fixture_server;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::fixture_server_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_adapter;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_attempt_log;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_attempt_log_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_figures;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_logs;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_replay;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_route_costs;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_tests;
pub use web::http_tls;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_tls_cache;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_tls_cache_tests;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_tls_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_usage_profile;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_views;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::http_views_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::mcp;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::replay_http;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::replay_index;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use web::replay_listener;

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
pub use coordinator::Coordinator;
pub use drain_view::{DrainJob, DrainView};
pub use elastic_reconciler::{
    ElasticReconcileEvent, ElasticReconciler, DEFAULT_RECONCILE_INTERVAL_MS,
};
pub use ended_jobs::{EndedJobFilter, EndedJobSummary};
pub use enrollment::{
    ElasticHostPhase, EnrolledHost, EnrolledHosts, EnrollmentAuthority, EnrollmentVerifier,
    GceJwtVerifier, VerifiedInstance, GOOGLE_JWKS_URL,
};
pub use fallback_pins::{fallback_pins_require_support, FallbackPins, STARTUP_FALLBACK_FILE};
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
pub use service::{proxy, serve};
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
