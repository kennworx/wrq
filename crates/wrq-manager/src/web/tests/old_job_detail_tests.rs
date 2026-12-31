//! Detail serde bindings from the pre-!1579 Mac client (81cc8b2e).
//! Schema annotations are omitted. Imported leaf bindings match that revision.
use serde::{Deserialize, Serialize};
use wrq_api::types::{
    AttemptEnd, JobLevelCell, JobSample, JobStep, LentMove, LentPlacement, Pause, Probe,
    ResourceFigures, Source, TlaDetailRun, TlaProgress, UsageProfile,
};

fn required_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

fn double_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub(super) enum PoolMode {
    #[serde(rename = "shares")]
    Shares,
    #[serde(rename = "limit")]
    Limit,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ForgejoViewSource {
    #[serde(rename = "forge")]
    pub forge: String,
    #[serde(rename = "project")]
    pub project: String,
    #[serde(rename = "commit", deserialize_with = "required_option")]
    pub commit: Option<String>,
    #[serde(rename = "run", deserialize_with = "required_option")]
    pub run: Option<u64>,
    #[serde(rename = "ref", deserialize_with = "required_option")]
    pub r#ref: Option<String>,
    #[serde(rename = "run_url", deserialize_with = "required_option")]
    pub run_url: Option<String>,
    #[serde(
        rename = "workflow_id",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub workflow_id: Option<Option<String>>,
    #[serde(
        rename = "actor",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub actor: Option<Option<String>>,
    #[serde(
        rename = "event",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub event: Option<Option<String>>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct OldJobDetail {
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "kind")]
    pub kind: String,
    #[serde(rename = "state")]
    pub state: String,
    #[serde(rename = "hold", deserialize_with = "required_option")]
    pub hold: Option<String>,
    #[serde(
        rename = "scratch_dir",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub scratch_dir: Option<Option<String>>,
    #[serde(rename = "pause_requested")]
    pub pause_requested: bool,
    #[serde(rename = "stopping_s", deserialize_with = "required_option")]
    pub stopping_s: Option<u64>,
    #[serde(rename = "pause", deserialize_with = "required_option")]
    pub pause: Option<Pause>,
    #[serde(
        rename = "freeze_ready",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub freeze_ready: Option<bool>,
    #[serde(rename = "outcome", deserialize_with = "required_option")]
    pub outcome: Option<String>,
    #[serde(
        rename = "written_bytes",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub written_bytes: Option<Option<i64>>,
    #[serde(rename = "log_bytes", default, skip_serializing_if = "Option::is_none")]
    pub log_bytes: Option<u64>,
    #[serde(
        rename = "archive_sha256",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub archive_sha256: Option<String>,
    #[serde(
        rename = "source_tree_sha256",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub source_tree_sha256: Option<String>,
    #[serde(rename = "priority")]
    pub priority: i32,
    #[serde(rename = "source")]
    pub source: Source,
    #[serde(rename = "forgejo", deserialize_with = "required_option")]
    pub forgejo: Option<ForgejoViewSource>,
    #[serde(rename = "host", deserialize_with = "required_option")]
    pub host: Option<String>,
    #[serde(rename = "cpus")]
    pub cpus: u32,
    #[serde(rename = "platforms", deserialize_with = "required_option")]
    pub platforms: Option<Vec<String>>,
    #[serde(rename = "cpu_ids")]
    pub cpu_ids: Vec<u32>,
    #[serde(rename = "pool_size", deserialize_with = "required_option")]
    pub pool_size: Option<u32>,
    #[serde(rename = "pool_mode", default, skip_serializing_if = "Option::is_none")]
    pub pool_mode: Option<PoolMode>,
    #[serde(rename = "pool_lent", default, skip_serializing_if = "Option::is_none")]
    pub pool_lent: Option<bool>,
    #[serde(rename = "mem_gib")]
    pub mem_gib: f64,
    #[serde(rename = "memory_note", deserialize_with = "required_option")]
    pub memory_note: Option<String>,
    #[serde(
        rename = "cpu_rounding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cpu_rounding: Option<String>,
    #[serde(rename = "queued_s_ago")]
    pub queued_s_ago: u64,
    #[serde(rename = "elapsed_s")]
    pub elapsed_s: u64,
    #[serde(rename = "cap_s", deserialize_with = "required_option")]
    pub cap_s: Option<u64>,
    #[serde(
        rename = "enforced_cap_s",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub enforced_cap_s: Option<u64>,
    #[serde(rename = "position", deserialize_with = "required_option")]
    pub position: Option<u64>,
    #[serde(rename = "lines")]
    pub lines: u64,
    #[serde(rename = "live")]
    pub live: bool,
    #[serde(rename = "container_count", deserialize_with = "required_option")]
    pub container_count: Option<u64>,
    #[serde(rename = "exit_code", deserialize_with = "required_option")]
    pub exit_code: Option<i32>,
    #[serde(rename = "expected", deserialize_with = "required_option")]
    pub expected: Option<String>,
    #[serde(rename = "note", deserialize_with = "required_option")]
    pub note: Option<String>,
    #[serde(rename = "submitted_at")]
    pub submitted_at: String,
    #[serde(rename = "ended_at", deserialize_with = "required_option")]
    pub ended_at: Option<String>,
    #[serde(rename = "spec", default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<String>,
    #[serde(rename = "size", default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(rename = "cache_id", default, skip_serializing_if = "Option::is_none")]
    pub cache_id: Option<String>,
    #[serde(rename = "workers", default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<u32>,
    #[serde(
        rename = "checkpoint_workers",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub checkpoint_workers: Option<Option<u32>>,
    #[serde(rename = "log_error", default, skip_serializing_if = "Option::is_none")]
    pub log_error: Option<String>,
    #[serde(
        rename = "waiting_for",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub waiting_for: Option<String>,
    #[serde(
        rename = "build_waiting",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub build_waiting: Option<String>,
    #[serde(
        rename = "has_build_log",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub has_build_log: Option<bool>,
    #[serde(rename = "attempt_number")]
    pub attempt_number: u64,
    #[serde(rename = "attempts")]
    pub attempts: Vec<AttemptEnd>,
    #[serde(rename = "attempt_started_at", deserialize_with = "required_option")]
    pub attempt_started_at: Option<String>,
    #[serde(rename = "steps")]
    pub steps: Vec<JobStep>,
    #[serde(rename = "series")]
    pub series: Vec<JobSample>,
    #[serde(rename = "last_output_s_ago", deserialize_with = "required_option")]
    pub last_output_s_ago: Option<u64>,
    #[serde(rename = "peak_mem_gib")]
    pub peak_mem_gib: f64,
    /// Observed bytes written in the current or last attempt, by container name. Missing readings are omitted.
    #[serde(
        rename = "container_written_bytes",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub container_written_bytes: Option<std::collections::BTreeMap<String, u64>>,
    #[serde(rename = "declared_cpus")]
    pub declared_cpus: u32,
    #[serde(rename = "admitted_cpus", deserialize_with = "required_option")]
    pub admitted_cpus: Option<u32>,
    #[serde(rename = "service", default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(rename = "sidecars", default, skip_serializing_if = "Option::is_none")]
    pub sidecars: Option<Vec<String>>,
    #[serde(rename = "lent_move", deserialize_with = "required_option")]
    pub lent_move: Option<LentMove>,
    #[serde(
        rename = "lent_placement",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub lent_placement: Option<LentPlacement>,
    #[serde(
        rename = "overload_frozen_ms",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub overload_frozen_ms: Option<u64>,
    #[serde(rename = "oom_reason", deserialize_with = "required_option")]
    pub oom_reason: Option<String>,
    #[serde(rename = "tla", default, skip_serializing_if = "Option::is_none")]
    pub tla: Option<TlaDetail>,
    #[serde(
        rename = "usage_profile",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub usage_profile: Option<Option<UsageProfile>>,
    #[serde(
        rename = "usage_profile_unavailable",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub usage_profile_unavailable: Option<String>,
    #[serde(
        rename = "resource_figures",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub resource_figures: Option<Option<ResourceFigures>>,
    #[serde(
        rename = "resource_figures_unavailable",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub resource_figures_unavailable: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct TlaDetail {
    #[serde(rename = "running_s")]
    pub running_s: u64,
    #[serde(rename = "cap_s")]
    pub cap_s: u64,
    #[serde(rename = "levels")]
    pub levels: Vec<Vec<Option<JobLevelCell>>>,
    #[serde(rename = "run")]
    pub run: TlaDetailRun,
    #[serde(rename = "resumes")]
    pub resumes: Vec<u64>,
    #[serde(rename = "progress", deserialize_with = "required_option")]
    pub progress: Option<TlaProgress>,
    #[serde(rename = "estimate_note", deserialize_with = "required_option")]
    pub estimate_note: Option<String>,
    #[serde(rename = "coarse")]
    pub coarse: bool,
    #[serde(rename = "disk_gib", deserialize_with = "required_option")]
    pub disk_gib: Option<f64>,
    #[serde(rename = "disk_cap_gib", deserialize_with = "required_option")]
    pub disk_cap_gib: Option<f64>,
    #[serde(rename = "probe", deserialize_with = "required_option")]
    pub probe: Option<Probe>,
}
