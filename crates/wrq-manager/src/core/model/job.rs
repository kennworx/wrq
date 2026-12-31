//! Defines durable job identity and submission-related records.
//! Serde records retain admission, source, checkpoint and client-facing metadata.

use super::{
    fmt, AttemptStatus, Deserialize, Outcome, PathBuf, Phase, Progress, Serialize, Source,
};
use crate::db_records::Stored;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    pub size: Option<wrq_core::Size>,
    pub timeout_secs: Option<u64>,
    pub memory_mib: Option<u64>,
}

/// What a model-checking job was admitted with: the CPUs, memory and time cap it holds, whatever
/// the host config says after a reload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Admitted {
    /// The CPUs it is pinned to, or its declared CPUs in the tests pool.
    pub cpus: u32,
    /// The request before it was rounded to whole cores, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_rounded_from: Option<u32>,
    /// The server's explanation of CPU rounding, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_rounding: Option<String>,
    /// The size of the pool it was admitted into, in CPUs. None for a job pinned to ids.
    #[serde(default)]
    pub pool_size: Option<u32>,
    /// The job's pool allocation is lent TLA CPUs rather than the tests pool.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pool_lent: bool,
    /// Its memory limit, in MiB.
    pub memory_mib: u64,
    /// Its size's time cap, in seconds.
    pub cap_secs: Option<u64>,
    /// Its size's disk cap, in MiB; none when the host sets none for the size.
    #[serde(default)]
    pub disk_cap_mib: Option<u64>,
}

/// Forge identity and resolved source for a CI job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgeSource {
    pub forge: String,
    /// Configured forge name, absent in older ledgers and client responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forge_name: Option<String>,
    pub repo_id: u64,
    pub run_id: u64,
    pub project: String,
    pub commit: Option<String>,
    pub run: Option<u64>,
    pub r#ref: Option<String>,
    /// Verified branch for policy, separate from the forge's abbreviated display ref.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// A matching run was checked even if it yielded no verified branch.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub branch_checked: bool,
    pub run_url: Option<String>,
    pub title: Option<String>,
    #[serde(default)]
    pub workflow_id: Option<String>,
    /// The original run trigger login, absent when not established.
    #[serde(default)]
    pub actor: Option<String>,
    /// The run event, absent when not established.
    #[serde(default)]
    pub event: Option<String>,
    pub resolved_repository: bool,
}

/// Bounded per-host waiting details for client job responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientWaiting {
    /// Host whose ledger supplied the details.
    pub host: String,
    /// Ledger numbers, absent when the job cannot use this host.
    pub numbers: Option<wrq_core::WaitingNumbers>,
    /// Short sentence for list output.
    pub short: String,
    /// Full sentence for status output.
    pub full: String,
    /// Whether a text or nested reason exceeded the client limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// The latest successful move of a lent-pool borrower.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LentMove {
    /// Time of the move, in Unix milliseconds.
    pub at_ms: u64,
    /// Destination CPU ids.
    pub cpu_ids: Vec<u32>,
}

stored_record! {
{#[derive(Clone)]}
pub struct Job as JobRecord : "Job" {
    /// Whether the bounded one-job log search has finished.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) forgejo_log_checked: bool,
    /// A complete poll withdrew this queued job before any attempt started.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) forgejo_poll_withdrawn: bool,
    /// Whether Forgejo supplied the name rather than wrq assigning the fallback `ci`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) forgejo_job_named: bool,
    /// Whether the CI workflow opted into load freeze when the job was queued.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ci_freeze_ready: bool,
    /// Whether this CI job still needs a final run metadata lookup if it settles first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) forgejo_trigger_pending: bool,
    /// What the job was admitted with; none while it waits, and none on a record kept before this was.
    #[serde(default)]
    pub admitted: Option<Admitted>,
    /// Wall-clock Unix ms when the current attempt was admitted (`Running`), used for elapsed
    /// time until the runner reports a started container attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) admitted_ms: Option<u64>,
    /// Latest successful lent-pool move, absent for old jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lent_move: Option<LentMove>,
    /// Read-time CPU placement for a live borrower, separate from its reservation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lent_placement: Option<String>,
    /// A widened cpuset awaiting a successful move, retained across a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lent_growth_pending: Option<Vec<u32>>,
    /// Launch CPUs a staged borrower may still occupy, even after reclaim or restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lent_launch_cpus: Option<Vec<u32>>,
    /// The direct launch cpuset, retained independently of later lent pool growth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) direct_lent_launch_cpus: Option<Vec<u32>>,
    /// A failed move may have left containers on different pools.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lent_placement_unknown: bool,
    /// Shared with published snapshots and invalidated before a cpuset move.
    #[serde(skip)]
    pub(crate) pool_placement_stale: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// What the run's history entry needs beyond the current attempt.
    #[serde(default)]
    ~[serde(with = "crate::db_records")]
    pub(crate) run: crate::history::RunTrack,
    /// Samples retained while a new checkpoint attempt is queued.
    #[serde(default)]
    pub(crate) prior_level_series: Vec<wrq_runner::LevelRecord>,
    /// The CPU and memory the job used and the time it waited for either, for the stats page.
    #[serde(default)]
    ~[serde(with = "crate::db_records")]
    pub(crate) meter: crate::meter::Meter,
    /// Known running milliseconds in earlier attempts, committed when a resume is queued.
    #[serde(default)]
    pub prior_running_ms: u64,
    /// Last complete checkpoint, preserved until a successful completion or a fresh submission.
    #[serde(default)]
    pub checkpoint: Option<wrq_runner::Checkpoint>,
    /// Bytes the kept checkpoint holds on its host; `wrq status --json` shows it.
    #[serde(default)]
    pub checkpoint_bytes: Option<u64>,
    /// Explicit resource overrides retained across subsequent resumes.
    #[serde(default)]
    pub resume: Option<Resume>,
    /// End evidence for each observed attempt, ordered by attempt number.
    #[serde(default)]
    ~[serde(with = "crate::db_records::sequence")]
    pub attempts: Vec<wrq_runner::AttemptEnd>,
    /// Current attempt's output record count, including omitted records, when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_lines: Option<u64>,
    /// Zero identifies the original attempt. Explicit noncacheable resubmissions increment it.
    #[serde(default)]
    pub attempt_number: u64,
    /// Container compatibility contract supplied by its declaration.
    #[serde(default)]
    pub platforms: Option<Vec<String>>,
    /// Committed placement; retained for TLA resubmission even after an attempt ends.
    #[serde(default)]
    pub host: Option<String>,
    pub id: String,
    pub source: Source,
    /// Forgejo metadata, absent for other jobs and older records.
    #[serde(default)]
    pub forgejo: Option<ForgeSource>,
    pub name: String,
    /// Started Compose services accepted as privileged at submission.
    #[serde(default)]
    pub privileged_services: Vec<String>,
    pub job_file: String,
    /// Saved opt-in from the selected declaration; absent in older records.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rerun_on_loss: bool,
    /// Critical job flag validated at arrival; never toggleable afterwards.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub critical: bool,
    /// Main service in a single-job listing, empty when the job has no sidecars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_service: Option<String>,
    pub args: Vec<String>,
    pub tree: PathBuf,
    /// SHA-256 digest (`sha256:<64-hex>`) of the uploaded `.tar.gz` bytes for container jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    /// SHA-256 digest (`sha256:<64-hex>`) of the canonical sorted source tree manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_tree_sha256: Option<String>,
    pub phase: Phase,
    pub outcome: Option<Outcome>,
    /// Final sampled bytes written by the attempt, absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_bytes: Option<u64>,
    /// Sum of observed engine log sizes at attempt teardown, not total bytes ever written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_bytes: Option<u64>,
    @[serde(rename = "submitted_at", with = "wrq_core::utc_millis")]
    pub submitted_ms: u64,
    pub cpu_ids: Vec<u32>,
    ~[serde(default, with = "crate::db_records::optional")]
    pub attempt: Option<AttemptStatus>,
    pub fault: Option<String>,
    /// The current attempt ended and is waiting for cleanup and final settlement.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cleaning_up: bool,
    /// Diagnostic retained when a version builds but its alias is not published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_build_warning: Option<String>,
    /// Most recent Manager control applied to this job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_note: Option<String>,
    /// Configured deadline of the last grant abandoned without runner confirmation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) start_not_confirmed_secs: Option<u32>,
    /// Instance selected before dispatch of a deadline-bearing grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) start_confirmation_instance: Option<String>,
    /// A close response proved the current attempt was already running.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) start_reconciled: bool,
    #[serde(default)]
    pub tla: Option<wrq_core::TlaInput>,
    #[serde(default)]
    pub expectation: Option<wrq_core::Expectation>,
    /// Declarations sharing this TLA content id, preserving source scope on cache hits.
    #[serde(default)]
    ~[serde(with = "crate::db_records::sequence")]
    pub references: Vec<JobReference>,
    #[serde(default)]
    pub priority: Option<i32>,
    /// A queued job that admission skips until released, with the reason it was held for.
    #[serde(default)]
    pub held: Option<String>,
    /// A running job whose containers are, or are to be, paused: its CPUs are free in the ledger.
    #[serde(default)]
    pub frozen: bool,
    /// This CI attempt reached its cumulative load-freeze cap; reload cannot make it eligible again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) ci_freeze_cap_reached: bool,
    /// The supervisor is to stop at its next checkpoint, ending the attempt `paused`.
    #[serde(default)]
    pub pause_requested: bool,
    /// When the job began stopping (a cancel, or the runner stopping it, as first seen); `None` once it leaves `Stopping`.
    #[serde(default)]
    @[serde(rename = "stopping_at", with = "wrq_core::utc_millis::optional")]
    pub stopping_ms: Option<u64>,
    #[serde(default)]
    @[serde(rename = "ended_at", with = "wrq_core::utc_millis::optional")]
    pub ended_ms: Option<u64>,
    /// Resolved TLA size selected at submission, including the history policy.
    #[serde(default)]
    pub size: Option<wrq_core::Size>,
    /// The one-job request of a Forgejo CI job; its config is written when admission pins it.
    #[serde(default)]
    ~[serde(with = "crate::db_records::optional")]
    pub ci: Option<crate::forgejo_job::CiJobRequest>,
    /// GitHub Actions JIT runner launch request; stripped from public responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) github_ci: Option<crate::github_launch::GithubCiRequest>,
    /// GitLab CI ephemeral runner launch request; stripped from public responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gitlab_ci: Option<crate::gitlab_launch::GitlabCiRequest>,
    /// Gitea Actions ephemeral runner launch request; stripped from public responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ~[serde(with = "crate::db_records::optional")]
    pub(crate) gitea_ci: Option<crate::gitea::launch::GiteaCiRequest>,
    /// Where the job stands. Image-build waiting may be saved; reply copies add live progress.
    #[serde(default)]
    pub progress: Option<Progress>,
    /// Per-host waiting details on client response copies, never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Vec<ClientWaiting>>,
    /// Whether waiting details were omitted for a response size or host limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub waiting_truncated: bool,
    /// The workers a TLC checkpoint fixes for a resume, filled in on the copies replies carry
    /// (which drop the job file the engine is read from); never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_workers: Option<u32>,
    /// The saved submission's selection before applying a scoped display reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_selection: Option<wrq_api::types::OriginalJobSelection>,
    /// Pause guidance computed from the full job for HTTP listing summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_steps: Option<[String; 4]>,
    /// Whether the job's host answers; `LostContact` while the host is silent or down.
    #[serde(default)]
    ~[serde(with = "crate::db_records")]
    pub contact: wrq_core::JobContact,
    /// Whole seconds of the host config's grace left while the job is `LostContact`.
    #[serde(default)]
    pub grace_left_secs: Option<u64>,
    /// A host-lost attempt still owns an exclusive claim on possibly occupied TLA CPUs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) host_lost_cpu_hold: bool,
    /// Runner instance bound to the current model attempt before sending its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) model_dispatch_instance: Option<String>,
    /// Number of re-preparations after proven stale starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prepared_start_retries: Option<u8>,
    /// The runner selected to prepare this attempt before any placement grant is issued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) placement_preparation: Option<crate::pool_placement_lease::Preparation>,
    /// This job's current attempt was created by fenced placement take-back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) placement_successor: bool,
    /// Last issued placement grant for this job's committed attempt and host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ~[serde(with = "crate::db_records::optional")]
    pub(crate) placement_lease: Option<crate::pool_placement_lease::Issued>,
    /// Current state of the assigned host, filled on status and ls replies.
    #[serde(default)]
    pub host_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lease: Option<String>,
    @[serde(with = "wrq_core::utc_millis")]
    pub(crate) lease_until: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    @[serde(rename = "lease_window", with = "super::optional_duration_millis")]
    pub(crate) lease_window_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lease_expired: bool,
}
}

impl fmt::Debug for Job {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("name", &self.name)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

stored_record! {
    {#[derive(Debug, Clone, PartialEq, Eq)]}
    pub struct JobReference as JobReferenceRecord : "JobReference" {
        pub source: Source,
        pub name: String,
        /// Last submission from this source, if recorded.
        #[serde(default)]
        @[serde(rename = "submitted_at", with = "wrq_core::utc_millis::optional")]
        pub submitted_ms: Option<u64>,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "wrq_core::JobContact")]
enum JobContactRecord {
    Running,
    LostContact { since_ms: u64 },
    HostLost,
}

impl Stored for wrq_core::JobContact {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        JobContactRecord::serialize(self, serializer)
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        JobContactRecord::deserialize(deserializer)
    }
}
