//! Replay serde bindings from the pre-!1579 Mac client (81cc8b2e).
//! Schema annotations are omitted; shared leaf types decode the same replay fields.
use super::old_job_detail_tests::PoolMode;
use serde::{Deserialize, Serialize};
use wrq_api::types::{
    AttemptEnd, ClientAttempt, ClientCheckpoint, ClientContact, ClientExpectation,
    ClientForgejoSource, ClientLevel, ClientMeter, ClientProgress, ClientReference, ClientResume,
    ClientRunTrack, ClientTlaInput, ClientWaiting, LentMove, LentPlacement, RunOutcome, Source,
};

fn required_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[expect(
    clippy::option_option,
    reason = "the frozen binding distinguishes missing and null"
)]
fn double_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

fn literal_clientreplay_phase<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    match value.as_deref() {
        None | Some("queued" | "running" | "ended") => Ok(value),
        Some(other) => Err(serde::de::Error::unknown_variant(
            other,
            &["queued", "running", "ended"],
        )),
    }
}

#[derive(Deserialize, Serialize)]
pub(in crate::http_tests) struct ClientJob {
    #[serde(
        rename = "manager_note",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub manager_note: Option<String>,
    #[serde(rename = "lent_move", default, skip_serializing_if = "Option::is_none")]
    pub lent_move: Option<LentMove>,
    #[serde(
        rename = "lent_growth_pending",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub lent_growth_pending: Option<Vec<u32>>,
    #[serde(
        rename = "lent_placement",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub lent_placement: Option<LentPlacement>,
    #[serde(rename = "attempts")]
    pub attempts: Vec<AttemptEnd>,
    #[serde(rename = "admitted", deserialize_with = "required_option")]
    pub admitted: Option<ClientAdmitted>,
    #[serde(rename = "run")]
    pub run: ClientRunTrack,
    #[serde(rename = "prior_level_series")]
    pub prior_level_series: Vec<ClientLevel>,
    #[serde(rename = "meter")]
    pub meter: ClientMeter,
    #[serde(rename = "prior_running_ms")]
    pub prior_running_ms: u64,
    #[serde(rename = "checkpoint", deserialize_with = "required_option")]
    pub checkpoint: Option<ClientCheckpoint>,
    #[serde(rename = "checkpoint_bytes", deserialize_with = "required_option")]
    pub checkpoint_bytes: Option<u64>,
    #[serde(rename = "resume", deserialize_with = "required_option")]
    pub resume: Option<ClientResume>,
    #[serde(rename = "attempt_number")]
    pub attempt_number: u64,
    #[serde(rename = "platforms", deserialize_with = "required_option")]
    pub platforms: Option<Vec<String>>,
    #[serde(rename = "host", deserialize_with = "required_option")]
    pub host: Option<String>,
    #[serde(rename = "id")]
    pub id: String,
    #[serde(rename = "source")]
    pub source: Source,
    #[serde(rename = "forgejo", deserialize_with = "required_option")]
    pub forgejo: Option<ClientForgejoSource>,
    #[serde(rename = "name")]
    pub name: String,
    #[serde(rename = "privileged_services")]
    pub privileged_services: Vec<String>,
    #[serde(rename = "job_file")]
    pub job_file: String,
    #[serde(rename = "args")]
    pub args: Vec<String>,
    #[serde(rename = "tree")]
    pub tree: String,
    #[serde(rename = "phase")]
    pub phase: String,
    #[serde(rename = "outcome", deserialize_with = "required_option")]
    pub outcome: Option<RunOutcome>,
    #[serde(
        rename = "written_bytes",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[expect(
        clippy::option_option,
        reason = "the frozen binding distinguishes missing and null"
    )]
    pub written_bytes: Option<Option<i64>>,
    #[serde(rename = "log_bytes", default, skip_serializing_if = "Option::is_none")]
    pub log_bytes: Option<u64>,
    /// Present for a single-job listing; empty when the job has no sidecars.
    #[serde(
        rename = "main_service",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub main_service: Option<String>,
    #[serde(rename = "submitted_at")]
    pub submitted_at: String,
    #[serde(rename = "cpu_ids")]
    pub cpu_ids: Vec<u32>,
    #[serde(rename = "attempt", deserialize_with = "required_option")]
    pub attempt: Option<ClientAttempt>,
    #[serde(rename = "fault", deserialize_with = "required_option")]
    pub fault: Option<String>,
    #[serde(rename = "tla", deserialize_with = "required_option")]
    pub tla: Option<ClientTlaInput>,
    #[serde(rename = "expectation", deserialize_with = "required_option")]
    pub expectation: Option<ClientExpectation>,
    #[serde(rename = "references")]
    pub references: Vec<ClientReference>,
    #[serde(rename = "priority", deserialize_with = "required_option")]
    pub priority: Option<i32>,
    #[serde(rename = "held", deserialize_with = "required_option")]
    pub held: Option<String>,
    #[serde(rename = "frozen")]
    pub frozen: bool,
    #[serde(rename = "pause_requested")]
    pub pause_requested: bool,
    #[serde(rename = "stopping_at", deserialize_with = "required_option")]
    pub stopping_at: Option<String>,
    #[serde(rename = "ended_at", deserialize_with = "required_option")]
    pub ended_at: Option<String>,
    #[serde(rename = "size", deserialize_with = "required_option")]
    pub size: Option<String>,
    #[serde(rename = "ci")]
    pub ci: (),
    #[serde(rename = "progress", deserialize_with = "required_option")]
    pub progress: Option<ClientProgress>,
    #[serde(rename = "waiting", default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Vec<ClientWaiting>>,
    #[serde(
        rename = "waiting_truncated",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub waiting_truncated: Option<bool>,
    #[serde(
        rename = "checkpoint_workers",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub checkpoint_workers: Option<u32>,
    #[serde(rename = "contact")]
    pub contact: ClientContact,
    #[serde(rename = "grace_left_secs", deserialize_with = "required_option")]
    pub grace_left_secs: Option<u64>,
    #[serde(rename = "host_state", deserialize_with = "required_option")]
    pub host_state: Option<String>,
    #[serde(rename = "lease_until")]
    pub lease_until: String,
}

#[derive(Deserialize, Serialize)]
pub(in crate::http_tests) struct ClientAdmitted {
    #[serde(rename = "cpus")]
    pub cpus: u32,
    #[serde(
        rename = "cpu_rounded_from",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cpu_rounded_from: Option<u32>,
    #[serde(
        rename = "cpu_rounding",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub cpu_rounding: Option<String>,
    #[serde(rename = "pool_size", deserialize_with = "required_option")]
    pub pool_size: Option<u32>,
    #[serde(rename = "pool_mode", default, skip_serializing_if = "Option::is_none")]
    pub pool_mode: Option<PoolMode>,
    #[serde(rename = "pool_lent", default, skip_serializing_if = "Option::is_none")]
    pub pool_lent: Option<bool>,
    #[serde(rename = "memory_mib")]
    pub memory_mib: u64,
    #[serde(rename = "cap_secs", deserialize_with = "required_option")]
    pub cap_secs: Option<u64>,
    #[serde(rename = "disk_cap_mib", deserialize_with = "required_option")]
    pub disk_cap_mib: Option<u64>,
}

#[derive(Deserialize, Serialize)]
pub(in crate::http_tests) struct ClientReplay {
    #[serde(rename = "next")]
    pub next: ReplayCursor,
    #[serde(rename = "text")]
    pub text: String,
    #[serde(rename = "stream", deserialize_with = "required_option")]
    pub stream: Option<String>,
    #[serde(rename = "service", deserialize_with = "required_option")]
    pub service: Option<String>,
    #[serde(rename = "gap")]
    pub gap: bool,
    #[serde(rename = "ended")]
    pub ended: bool,
    #[serde(rename = "exit_code", deserialize_with = "required_option")]
    pub exit_code: Option<i32>,
    /// Current job phase: queued, running or ended.
    #[serde(
        rename = "phase",
        default,
        deserialize_with = "literal_clientreplay_phase",
        skip_serializing_if = "Option::is_none"
    )]
    pub phase: Option<String>,
    /// Output remains after this chunk.
    #[serde(rename = "more", default, skip_serializing_if = "Option::is_none")]
    pub more: Option<bool>,
    /// One-based attempt containing this output; absent on older coordinators.
    #[serde(rename = "attempt", default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    /// The requested cursor belonged to another attempt and was reset.
    #[serde(
        rename = "attempt_changed",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub attempt_changed: Option<bool>,
    /// Present at the first chunk or the final chunk of an ended job when available.
    #[serde(rename = "wait_job", default, skip_serializing_if = "Option::is_none")]
    pub wait_job: Option<ReplayJob>,
}

#[derive(Deserialize, Serialize)]
pub(in crate::http_tests) struct ReplayCursor {
    #[serde(rename = "seq")]
    pub seq: u64,
    #[serde(rename = "offset")]
    pub offset: u64,
}

#[derive(Deserialize, Serialize)]
pub(in crate::http_tests) struct ReplayJob {
    #[serde(rename = "main_service", deserialize_with = "required_option")]
    pub main_service: Option<String>,
    #[serde(rename = "job")]
    pub job: ClientJob,
}
