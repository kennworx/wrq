//! Wire records and the atomic coordinator state. Times are Unix milliseconds; a log cursor is
//! the last emitted runner sequence. None of these records contains a live client connection.
#![allow(
    missing_docs,
    reason = "wire fields and persisted units are documented together"
)]

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, path::PathBuf};
use wrq_core::Ledger;
use wrq_runner::{Attempt, LogLine, Outcome, Phase, ResourceUse, Step};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Source {
    pub project: String,
    pub worktree: String,
    pub agent: Option<String>,
    /// The git branch of the worktree when it was submitted (the short commit when detached);
    /// absent for a job recorded before it was kept, and for a source with no git.
    #[serde(default)]
    pub branch: Option<String>,
    /// Repository identity for declared base image alias ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Client-supplied submitter label, not an authenticated identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

impl Source {
    pub(crate) fn for_pool(&self, forge: Option<(&ForgeSource, bool)>) -> wrq_core::PoolJobSource {
        wrq_core::PoolJobSource {
            project: self.project.clone(),
            branch: forge.map_or_else(|| self.branch.clone(), |(forge, _)| forge.branch.clone()),
            repository: self.repository.clone(),
            forge: forge.map(|(forge, job_named)| wrq_core::PoolForgeSource {
                forge: forge.forge.clone(),
                forge_name: forge.forge_name.clone(),
                job_named,
                repository: if forge.resolved_repository {
                    forge.project.clone()
                } else {
                    self.project.clone()
                },
                actor: forge.actor.clone(),
                event: forge.event.clone(),
                r#ref: forge.r#ref.clone(),
            }),
        }
    }

    /// Show a worktree's reference without replacing the recorded job owner.
    pub(crate) fn with_reference(&self, reference: &Self) -> Self {
        Self {
            owner: self.owner.clone(),
            ..reference.clone()
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Submission {
    pub id: String,
    pub source: Source,
    pub job_file: String,
    /// Coordinator-only declaration carried separately from legacy-compatible TOML.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rerun_on_loss: bool,
    /// Run ASAP bypassing numeric priority, non-critical reservations, and skip-ahead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub critical: bool,
    /// Bypass cached ended results and start a fresh attempt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_cache: bool,
    pub name: String,
    pub args: Vec<String>,
    pub archive: String,
    /// Only run sets this secret, generated before submit for safe retransmission.
    pub lease: Option<String>,
    /// Minimum foreground lease window requested by the client, including call headroom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_window_ms: Option<u64>,
    #[serde(default)]
    pub tla: Option<wrq_core::TlaInput>,
    /// Optional expected canonical source tree SHA-256 (`sha256:<64-hex>`) enforced on upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_source_sha256: Option<String>,
}

// Raw declarations and archives may carry secrets; debug only identifying metadata.
impl fmt::Debug for Submission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Submission")
            .field("id", &self.id)
            .field("source", &self.source)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A presented Manager credential. Its value is never shown in debug output.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ManagerCredential(pub(crate) String);

impl ManagerCredential {
    /// Read a private, nonempty credential file, treating a refusal as absence.
    pub fn read(path: &std::path::Path) -> Option<Self> {
        crate::forgejo::read_token(path).ok().map(Self)
    }
}

impl fmt::Debug for ManagerCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    /// Limit the HTTP status list without changing the exec protocol.
    #[serde(skip)]
    pub(crate) bounded_status: bool,
    /// Apply HTTP status series limits without changing exec responses.
    #[serde(skip)]
    pub(crate) http_status: bool,
    /// Explicit recovery overrides; absent on older clients and on other verbs.
    #[serde(default)]
    pub resume: Option<Resume>,
    /// Smaller initial size requested by a saved-input replacement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_size: Option<wrq_core::Size>,
    pub version: u32,
    pub verb: String,
    pub submission: Option<Submission>,
    pub id: Option<String>,
    pub worktree: Option<String>,
    /// Credential presented only for Manager job controls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_credential: Option<ManagerCredential>,
    /// Exact project scope for bulk cancellation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_project: Option<String>,
    /// Bounded HTTP job-list page size, when explicitly requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Job id after which the HTTP job list continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    pub after: u64,
    /// Read the build-to-attempt feed instead of the legacy wait log.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub build_feed: bool,
    /// First wait only: if the job already ended, check retention without replaying output.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verdict_only: bool,
    pub lease: Option<String>,
    #[serde(default)]
    pub priority: Option<i32>,
    /// Why a job is held; shown beside the hold in `status`.
    #[serde(default)]
    pub reason: Option<String>,
    /// Deploy drain limit in minutes; zero waits indefinitely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_limit_minutes: Option<u64>,
    /// The `runs` verb: which runs of a key to list.
    #[serde(default)]
    pub runs: Option<crate::RunQuery>,
    /// Minimum image age in seconds for unlabelled adoption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_s: Option<u64>,
    /// Include images Docker reports as dangling.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dangling: bool,
    /// Host selected for image operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Image identities explicitly approved in a preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_ids: Option<Vec<String>>,
    /// Operator acknowledgement of single-runner engine quiescence for job image cleanup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub engine_quiescent: bool,
}

impl Request {
    pub fn new(verb: &str) -> Self {
        Self {
            bounded_status: false,
            http_status: false,
            resume: None,
            replacement_size: None,
            version: wrq_core::PROTOCOL_VERSION,
            verb: verb.into(),
            submission: None,
            id: None,
            worktree: None,
            manager_credential: None,
            cancel_project: None,
            limit: None,
            before: None,
            after: 0,
            build_feed: false,
            verdict_only: false,
            lease: None,
            priority: None,
            reason: None,
            hold_limit_minutes: None,
            runs: None,
            min_age_s: None,
            dangling: false,
            image_ids: None,
            engine_quiescent: false,
            host: None,
        }
    }
}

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

#[derive(Clone, Serialize, Deserialize)]
pub struct Job {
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
    pub(crate) run: crate::history::RunTrack,
    /// Samples retained while a new checkpoint attempt is queued.
    #[serde(default)]
    pub(crate) prior_level_series: Vec<wrq_runner::LevelRecord>,
    /// The CPU and memory the job used and the time it waited for either, for the stats page.
    #[serde(default)]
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
    pub submitted_ms: u64,
    pub cpu_ids: Vec<u32>,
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
    pub stopping_ms: Option<u64>,
    #[serde(default)]
    pub ended_ms: Option<u64>,
    /// Resolved TLA size selected at submission, including the history policy.
    #[serde(default)]
    pub size: Option<wrq_core::Size>,
    /// The one-job request of a Forgejo CI job; its config is written when admission pins it.
    #[serde(default)]
    pub ci: Option<crate::forgejo_job::CiJobRequest>,
    /// GitHub Actions JIT runner launch request; stripped from public responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) github_ci: Option<crate::github_launch::GithubCiRequest>,
    /// GitLab CI ephemeral runner launch request; stripped from public responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gitlab_ci: Option<crate::gitlab_launch::GitlabCiRequest>,
    /// Gitea Actions ephemeral runner launch request; stripped from public responses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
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
    pub(crate) placement_lease: Option<crate::pool_placement_lease::Issued>,
    /// Current state of the assigned host, filled on status and ls replies.
    #[serde(default)]
    pub host_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lease: Option<String>,
    pub(crate) lease_until: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) lease_window_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) lease_expired: bool,
}

fn waiting_for(
    ledger: &wrq_core::Ledger,
    pool: Option<&wrq_core::Pool>,
    id: &wrq_core::JobId,
    waits: Option<&BTreeMap<wrq_core::JobId, String>>,
) -> Option<String> {
    let Some(pool) = pool else {
        return ledger.waiting_reason(id);
    };
    if pool.queue_hold().is_some() {
        return pool.waiting_reason(pool.hosts.keys().next()?, id);
    }
    let reasons: Vec<_> = pool
        .hosts
        .keys()
        .filter_map(|host| {
            let reason = pool.waiting_reason(host, id);
            let service = waits.and_then(|waits| {
                service_waiting_reason(waits, id, reason.as_deref(), Some((pool, host)))
            });
            service
                .or(reason.as_deref())
                .map(|reason| format!("{reason} on {host}"))
        })
        .collect();
    (!reasons.is_empty()).then(|| reasons.join("; "))
}

/// Where a job stands. A queued job has a `position` in the global queue and what it
/// `waiting_for`; a running TLA job has the counters and the estimate of its level series.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// Place in the queue, counted from one.
    pub position: Option<u64>,
    /// What a queued job waits for, per host when the pool has several.
    pub waiting_for: Option<String>,
    /// A running TLA job's counters and estimate.
    pub tla: Option<wrq_runner::TlaProgress>,
    /// A running TLA job against the earlier runs of its configuration: its time at its level
    /// against the previous run's, and the estimate from them. It replaces the single-run
    /// estimate in the text; a coordinator that does not send it leaves that in place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<wrq_runner::RunComparison>,
    /// For a TLA or Quint job: the disk the run history uses against its cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<crate::HistoryDisk>,
    /// For a container job the host's memory cap lowered: what it declared and what it runs with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_cap: Option<wrq_core::MemoryCap>,
    /// A running TLA or Quint job's engine workers against the CPUs it holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<Workers>,
    /// A running TLA or Quint job's engine data against the disk cap of its size, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskUse>,
}

/// A model check's engine data (scratch, recovery copy and emitted model) against its disk cap, in
/// bytes; the supervisor stops the engine when `bytes` reaches `cap_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUse {
    /// The size the supervisor last measured.
    pub bytes: u64,
    /// The cap of the job's size.
    pub cap_bytes: u64,
}

impl fmt::Display for DiskUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let tenths = |bytes: u64| bytes / (1 << 30) * 10 + bytes % (1 << 30) / ((1 << 30) / 10);
        let (used, cap) = (tenths(self.bytes), tenths(self.cap_bytes));
        write!(
            f,
            "disk {}.{} of {}.{} GiB",
            used / 10,
            used % 10,
            cap / 10,
            cap % 10
        )
    }
}

/// The threads a model checker runs (its `-workers`) against the CPUs its job holds. tlx runs one
/// per CPU; TLC recovers only with the count that wrote its checkpoint, whatever the job holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workers {
    /// The engine's threads.
    pub workers: u32,
    /// The CPUs the job holds.
    pub cpus: u32,
}

impl fmt::Display for Workers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "workers {} of {} CPUs", self.workers, self.cpus)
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobReference {
    pub source: Source,
    pub name: String,
    /// Last submission from this source; older snapshots fall back to the job's original time.
    #[serde(default)]
    pub submitted_ms: Option<u64>,
}

/// Public attempt facts. Logs and Docker replay counts remain in the runner's files, never in
/// SQLite or in status/list responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttemptStatus {
    /// At most one thousand rows: older adjacent levels are merged.
    #[serde(default)]
    pub level_series: Vec<wrq_runner::LevelRecord>,
    /// The latest level fact sequence the coordinator has stored for the attempt.
    #[serde(default)]
    pub level_sequence: u64,
    #[serde(default)]
    pub facts: Option<wrq_runner::ExecFacts>,
    pub host: String,
    /// Scratch directory used by the active attempt, absent once it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scratch_dir: Option<PathBuf>,
    pub started_ms: u64,
    /// The enforced timeout of this attempt, absent from older observations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    pub ended_ms: Option<u64>,
    pub memory_limit: u64,
    #[serde(deserialize_with = "restore_usage")]
    pub usage: ResourceUse,
    pub last_output_ms: Option<u64>,
    pub steps: Vec<Step>,
    pub diagnostics: Vec<String>,
    #[serde(default)]
    pub series: Vec<ResourceSample>,
    #[serde(default, skip_serializing_if = "CpuHistory::is_empty")]
    pub(crate) cpu_history: CpuHistory,
    /// The runner has paused the attempt's containers.
    #[serde(default)]
    pub frozen: bool,
    /// Time spent frozen by overload control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overload_freeze: Option<wrq_runner::FreezeTime>,
    /// Instance that reported the pool attempt, retained until the next observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) runner_instance: Option<String>,
    /// The runner has delivered the pause request to the supervisor.
    #[serde(default)]
    pub pause_requested: bool,
    /// Why the attempt ended out of memory when its containers together passed the job's quota.
    #[serde(default)]
    pub oom_reason: Option<String>,
    /// The lines of the attempt's log when it ended, counted once so the job list never reads the
    /// attempt's file to show them; none while it runs and for one that ended before this.
    #[serde(default)]
    pub log_lines: Option<u64>,
}

/// A bounded history of observed usage; timestamp is Unix milliseconds, CPU use thousandths
/// of a CPU and memory bytes. At most 120 samples are retained per attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSample {
    pub timestamp_ms: u64,
    pub cpu_millis: u64,
    pub memory: u64,
    /// Per-container cgroup memory in MiB, absent for older samples.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub containers: std::collections::BTreeMap<String, wrq_runner::ContainerMemory>,
}

/// One CPU reading per elapsed-time bucket. Double the width when the attempt outgrows
/// the buckets, keeping the earliest reading in merged buckets. The latest detail reading
/// uses the remaining slot in the list response.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(crate) struct CpuHistory {
    width_ms: u64,
    pub(crate) points: Vec<(u64, u64)>,
}

impl CpuHistory {
    pub(crate) fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    fn push(&mut self, timestamp_ms: u64, cpu_millis: u64) {
        const BUCKETS: u64 = 59;
        let origin = self.points.first().map_or(timestamp_ms, |point| point.0);
        let elapsed = |time: u64| time.saturating_sub(origin);
        let mut width = self.width_ms.max(1000);
        while elapsed(timestamp_ms) / width >= BUCKETS {
            width *= 2;
        }
        if width != self.width_ms {
            self.points.dedup_by_key(|point| elapsed(point.0) / width);
            self.width_ms = width;
        }
        let bucket = elapsed(timestamp_ms) / width;
        if self
            .points
            .last()
            .is_none_or(|point| elapsed(point.0) / width < bucket)
        {
            self.points.push((timestamp_ms, cpu_millis));
        }
    }
}

pub(crate) const ATTEMPT_CLEANUP_PENDING: &str = "attempt cleanup is not complete";

impl AttemptStatus {
    pub(crate) fn record_usage(
        &mut self,
        previous: Option<&mut Self>,
        sampled_at: Option<u64>,
        running: bool,
    ) {
        if let Some(previous) = previous {
            self.series = std::mem::take(&mut previous.series);
            if running {
                self.cpu_history = std::mem::take(&mut previous.cpu_history);
            }
        }
        if running && self.cpu_history.is_empty() {
            // Older saved attempts have only the detail series. Seed from all available readings
            // before the next sample can evict one.
            for sample in &self.series {
                self.cpu_history
                    .push(sample.timestamp_ms, sample.cpu_millis);
            }
        }
        if let Some(timestamp_ms) = sampled_at.filter(|at| {
            self.series
                .last()
                .is_none_or(|sample| at.saturating_sub(sample.timestamp_ms) >= 1000)
        }) {
            if running {
                self.cpu_history.push(timestamp_ms, self.usage.cpu_millis);
            }
            self.series.push(ResourceSample {
                timestamp_ms,
                cpu_millis: self.usage.cpu_millis,
                memory: self.usage.memory,
                containers: self.usage.containers.clone(),
            });
            if self.series.len() > 120 {
                self.series.remove(0);
            }
        }
    }
}

fn restore_usage<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ResourceUse, D::Error> {
    let mut usage = ResourceUse::deserialize(deserializer)?;
    usage.running_container_ids = None;
    Ok(usage)
}

impl From<&Attempt> for AttemptStatus {
    fn from(attempt: &Attempt) -> Self {
        Self {
            level_series: attempt.level_series.clone(),
            level_sequence: 0,
            facts: attempt.facts.clone(),
            host: attempt.host.clone(),
            scratch_dir: (attempt.phase != Phase::Ended)
                .then(|| attempt.scratch_dir.clone())
                .flatten(),
            started_ms: attempt.started_ms,
            timeout_ms: Some(attempt.timeout_ms),
            ended_ms: attempt.ended_ms,
            memory_limit: attempt.memory_limit,
            usage: attempt.usage.clone(),
            last_output_ms: attempt.last_output_ms,
            steps: attempt.steps.clone(),
            diagnostics: attempt.diagnostics.clone(),
            series: Vec::new(),
            cpu_history: CpuHistory::default(),
            frozen: attempt.frozen,
            overload_freeze: (attempt.overload_freeze != Default::default())
                .then(|| attempt.overload_freeze.clone()),
            runner_instance: attempt.observed_instance.clone(),
            pause_requested: attempt.pause_requested,
            oom_reason: attempt.oom_reason.clone(),
            log_lines: None,
        }
    }
}

impl Job {
    pub(crate) fn pool_source(&self, legacy_forge: Option<&str>) -> wrq_core::PoolJobSource {
        let mut source = self.source.for_pool(
            self.forgejo
                .as_ref()
                .map(|forge| (forge, self.forgejo_job_named)),
        );
        if let Some(forge) = &mut source.forge {
            forge.forge_name = forge
                .forge_name
                .take()
                .or_else(|| legacy_forge.map(str::to_owned));
        }
        source
    }

    /// Keep timing and end evidence when an observation succeeds.
    pub(crate) fn record_observed_attempt(&mut self, result: &anyhow::Result<wrq_runner::Attempt>) {
        if let Ok(attempt) = result {
            self.record_attempt_end(attempt);
        }
    }

    /// Keep the first end evidence reported for an attempt.
    fn record_attempt_end(&mut self, attempt: &wrq_runner::Attempt) {
        let number = self.attempt_number;
        if let Some(previous) = number.checked_sub(1).and_then(|n| {
            self.attempts
                .iter_mut()
                .find(|row| u64::from(row.attempt) == n)
        }) {
            if previous.waited_s.is_none() {
                previous.waited_s = previous
                    .ended_at
                    .and_then(|end| attempt.started_ms.checked_sub(end))
                    .map(|ms| ms / 1000);
            }
        }
        if let Some(end) = &attempt.end {
            if let Err(index) = self
                .attempts
                .binary_search_by_key(&end.attempt, |row| row.attempt)
            {
                let mut row = end.clone();
                row.started_at = Some(attempt.started_ms);
                row.ended_at = attempt.ended_ms;
                self.attempts.insert(index, row);
            }
        }
    }

    /// Add a settled attempt once; unknown attempts contribute no known bytes.
    pub(crate) fn record_attempt_bytes(&mut self, previous: Phase, attempt: &wrq_runner::Attempt) {
        if matches!(previous, Phase::Ended | Phase::Paused) {
            return;
        }
        if let Some(bytes) = attempt.written_bytes {
            self.written_bytes = Some(self.written_bytes.unwrap_or(0).saturating_add(bytes));
        }
        if let Some(bytes) = attempt.log_bytes {
            self.log_bytes = Some(self.log_bytes.unwrap_or(0).saturating_add(bytes));
        }
    }

    fn legacy_log_reserve_mib(&self) -> u64 {
        if self.tla.is_some() || self.is_ci() {
            return wrq_core::ENGINE_LOG_CAP_MIB;
        }
        let count = || -> Option<usize> {
            let file = wrq_core::JobFile::parse_saved(&self.job_file).ok()?;
            let job = file.job(&self.name).ok()?;
            let compose = crate::submit::saved_compose(&self.tree, &job.compose).ok()?;
            Some(compose.started_by(&job.service).ok()?.len())
        };
        count().map_or_else(
            || {
                eprintln!(
                    "wrq: job {}: engine log reserve unknown; saved Compose graph unavailable",
                    self.id
                );
                u64::MAX
            },
            |n| n as u64 * wrq_core::ENGINE_LOG_CAP_MIB,
        )
    }

    /// Group container figures by their stable identity, when known at admission.
    pub(crate) fn figures_key(&self) -> Option<crate::run_figures::FiguresKey> {
        if let Some(ci) = &self.ci {
            let source = self.forgejo.as_ref()?;
            if source.repo_id == 0 {
                return None;
            }
            return Some(self.ci_figures_key(source, ci.workflow_id.clone()?, ci.scoped_history));
        }
        if self.github_ci.is_some() || self.gitlab_ci.is_some() || self.gitea_ci.is_some() {
            let source = self.forgejo.as_ref()?;
            if source.repo_id == 0 {
                return None;
            }
            return Some(self.ci_figures_key(source, self.name.clone(), true));
        }
        let container = wrq_core::JobFile::parse_saved(&self.job_file)
            .and_then(|file| file.kind(&self.name))
            .ok()
            == Some(wrq_core::Kind::Container);
        container.then(|| crate::run_figures::FiguresKey::Container {
            project: self.source.project.clone(),
            job: self.name.clone(),
        })
    }

    /// Group a waiting job by the workflow known before admission freezes it.
    pub(crate) fn waiting_figures_key(&self) -> Option<crate::run_figures::FiguresKey> {
        if let Some(ci) = &self.ci {
            let source = self.forgejo.as_ref()?;
            if source.repo_id == 0 {
                return None;
            }
            return Some(self.ci_figures_key(
                source,
                source.workflow_id.clone()?,
                ci.scoped_history,
            ));
        }
        if self.github_ci.is_some() || self.gitlab_ci.is_some() || self.gitea_ci.is_some() {
            return self.figures_key();
        }
        self.figures_key()
    }

    fn ci_figures_key(
        &self,
        source: &ForgeSource,
        workflow: String,
        scoped: bool,
    ) -> crate::run_figures::FiguresKey {
        use crate::run_figures::FiguresKey;
        // Legacy CI ids keep using the legacy history. Scoped CI ids use only their forge's history.
        let forge_name = source.forge_name.as_ref().filter(|_| scoped);
        if let Some(forge_name) = forge_name {
            FiguresKey::NamedCi {
                forge_name: forge_name.clone(),
                repo_id: source.repo_id,
                workflow,
                job: self.name.clone(),
            }
        } else {
            FiguresKey::Ci {
                repo_id: source.repo_id,
                workflow,
                job: self.name.clone(),
            }
        }
    }

    pub(crate) fn invalidate_cpu_inventory(&mut self) {
        if let Some(attempt) = &mut self.attempt {
            attempt.usage.running_container_ids = None;
        }
    }

    pub(crate) fn freeze_ready(&self) -> bool {
        if self.is_ci() {
            return self.ci_freeze_ready;
        }
        wrq_core::JobFile::parse_saved(&self.job_file)
            .is_ok_and(|file| file.job(&self.name).is_ok_and(|job| job.freeze))
    }

    /// Pin the job to what the ledger admitted it with. `cap_secs` and `disk_cap_mib` are the time
    /// cap and the disk cap of its size in the config of the host that admitted it; a container job
    /// has neither.
    pub(crate) fn record_admission(
        &mut self,
        admission: &wrq_core::Admission,
        cap_secs: Option<u64>,
        disk_cap_mib: Option<u64>,
    ) {
        if let Some(ci) = &mut self.ci {
            ci.workflow_id = self
                .forgejo
                .as_ref()
                .and_then(|source| source.workflow_id.clone());
        }
        self.cpu_ids.clone_from(&admission.cpus);
        self.admitted_ms = Some(crate::service::now());
        self.admitted = Some(Admitted {
            cpus: u32::try_from(admission.cpu_count()).unwrap_or(u32::MAX),
            cpu_rounded_from: admission.cpu_rounded_from,
            cpu_rounding: admission.cpu_rounded_from.map(|asked| {
                format!(
                    "asked {asked} CPU{}, got {}: whole cores",
                    if asked == 1 { "" } else { "s" },
                    admission.cpu_count()
                )
            }),
            pool_size: admission
                .tests_pool
                .as_ref()
                .map(|share| u32::try_from(share.ids.len()).unwrap_or(u32::MAX)),
            pool_lent: admission
                .tests_pool
                .as_ref()
                .is_some_and(|share| share.lent),
            memory_mib: admission.memory_mib,
            cap_secs,
            disk_cap_mib,
        });
    }

    /// Effective `(started_ms, ended_ms)` for elapsed-time views: the current attempt's timestamps
    /// once started (`started_ms > 0`) or ended, or the job's admission timestamp while
    /// `Running`/`Stopping` before the runner reports a started attempt.
    pub(crate) fn active_times(&self) -> Option<(u64, Option<u64>)> {
        if let Some(attempt) = self
            .attempt
            .as_ref()
            .filter(|a| a.started_ms > 0 || a.ended_ms.is_some())
        {
            return Some((attempt.started_ms, attempt.ended_ms));
        }
        matches!(self.phase, Phase::Running | Phase::Stopping)
            .then_some(self.admitted_ms)
            .flatten()
            .map(|start| (start, self.ended_ms))
    }

    /// The memory limit from an observed attempt or its retained admission, in bytes.
    pub(crate) fn retained_memory_bytes(&self) -> Option<u64> {
        self.attempt
            .as_ref()
            .map(|attempt| attempt.memory_limit)
            .filter(|&limit| limit != 0)
            .or_else(|| {
                self.admitted
                    .as_ref()
                    .map(|admitted| admitted.memory_mib.saturating_mul(1 << 20))
            })
    }

    /// A reservation by itself does not establish where the containers run.
    pub(crate) fn lent_placement(&self, ledger: &wrq_core::Ledger) -> Option<&'static str> {
        if !self.admitted.as_ref().is_some_and(|a| a.pool_lent)
            || !matches!(self.phase, Phase::Running | Phase::Stopping)
        {
            return None;
        }
        if self.lent_placement_unknown
            || self
                .pool_placement_stale
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Some("unknown");
        }
        if self.attempt.is_none() || self.lent_growth_pending.is_some() {
            return Some("pending");
        }
        Some(match &self.lent_move {
            Some(moved)
                if ledger
                    .config()
                    .tests_pool()
                    .is_some_and(|p| p.cpus == moved.cpu_ids) =>
            {
                "tests"
            }
            Some(moved) => {
                let id = wrq_core::JobId::new(&self.id);
                let matches_share = ledger
                    .running()
                    .iter()
                    .find(|admission| admission.id == id)
                    .and_then(|admission| admission.tests_pool.as_ref())
                    .is_some_and(|share| share.lent && share.ids == moved.cpu_ids);
                if matches_share {
                    "lent"
                } else {
                    "unknown"
                }
            }
            _ => "unknown",
        })
    }

    /// The engine data of the running attempt, as its latest sample measured it, against the disk
    /// cap the job was admitted with; none without a cap or before the first sample.
    pub(crate) fn disk_use(&self) -> Option<DiskUse> {
        let cap_mib = self.admitted.as_ref()?.disk_cap_mib?;
        let sample = self.attempt.as_ref()?.level_series.last()?;
        Some(DiskUse {
            bytes: sample.resources.disk_bytes,
            cap_bytes: cap_mib << 20,
        })
    }

    /// Why the job is paused; `None` unless it is in the paused phase with a pause for outcome.
    pub fn pause_kind(&self) -> Option<wrq_runner::PauseKind> {
        match &self.outcome {
            Some(Outcome::Paused(pause)) if self.phase == Phase::Paused => Some(pause.kind),
            _ => None,
        }
    }

    /// The checkpoint the job is kept for: one that an ended job no longer holds.
    pub(crate) fn kept_checkpoint(&self) -> Option<&wrq_runner::Checkpoint> {
        self.checkpoint
            .as_ref()
            .filter(|_| self.phase != wrq_runner::Phase::Ended)
    }

    pub(crate) fn start_confirmation_note(&self) -> Option<String> {
        if self.start_reconciled {
            Some("start reconciled: runner confirmed the attempt was already running".into())
        } else {
            self.start_not_confirmed_secs
                .map(|secs| format!("start not confirmed after {secs} s"))
        }
    }

    pub(crate) fn rejects_start_report(&self, attempt: &Attempt) -> bool {
        self.start_not_confirmed_secs.is_some() && attempt.id != self.attempt_id()
    }

    /// Storage and container identity of the current attempt; the job id remains its content id.
    pub(crate) fn attempt_id(&self) -> String {
        self.attempt_id_at(self.attempt_number)
    }

    pub(crate) fn launch_id(&self) -> String {
        if self.is_ci() {
            self.id.clone()
        } else {
            self.attempt_id()
        }
    }

    pub(crate) fn checks_launch_settlement(&self) -> bool {
        self.direct_lent_launch_cpus.is_some()
            || wrq_core::JobFile::parse_saved(&self.job_file).is_ok_and(|file| {
                file.job(&self.name)
                    .is_ok_and(|job| job.tools && job.image.is_some())
            })
    }

    pub(crate) fn attempt_id_at(&self, number: u64) -> String {
        if number == 0 {
            self.id.clone()
        } else {
            format!("{}-{number}", self.id)
        }
    }
    /// Last submission in the requested worktree, or across sources when no scope is given.
    pub(crate) fn submitted_in(&self, worktree: Option<&str>) -> u64 {
        self.references
            .iter()
            .filter(|reference| worktree.is_none_or(|tree| tree == reference.source.worktree))
            .filter_map(|reference| reference.submitted_ms)
            .max()
            .unwrap_or(self.submitted_ms)
    }

    pub(crate) fn settled_lease_history(&self) -> bool {
        self.placement_lease.is_some()
            && self.phase == Phase::Ended
            && self.contact != wrq_core::JobContact::HostLost
            && self.attempt.is_some()
    }

    pub(crate) fn is_cleaning_up(&self) -> bool {
        matches!(self.phase, Phase::Running | Phase::Stopping)
            && (self.cleaning_up || self.fault.as_deref() == Some(ATTEMPT_CLEANUP_PENDING))
    }

    /// Keep the known wire phase until the attempt can be settled.
    pub(crate) fn reported_phase(&self) -> Phase {
        if self.is_cleaning_up() {
            Phase::Stopping
        } else {
            self.phase
        }
    }

    /// The last successful CPU reading's age, or None if the job has never been sampled.
    #[must_use]
    pub fn cpu_reading_age_ms(&self, now: u64) -> Option<u64> {
        (self.meter.used_at_ms != 0).then(|| now.saturating_sub(self.meter.used_at_ms))
    }

    /// Whether a recent CPU reading excludes a running container.
    #[must_use]
    pub fn cpu_reading_partial(&self, now: u64) -> bool {
        self.cpu_reading_age_ms(now).is_some_and(|ms| ms <= 40_000)
            && self
                .attempt
                .as_ref()
                .is_some_and(|attempt| attempt.usage.cpu_reading_partial)
    }

    /// Why the current CPU reading is partial or unavailable.
    #[must_use]
    pub fn cpu_reading_reason(&self, now: u64) -> Option<&str> {
        if self.is_cleaning_up() || !matches!(self.phase, Phase::Running | Phase::Stopping) {
            return None;
        }
        self.attempt
            .as_ref()
            .and_then(|attempt| attempt.usage.cpu_reading_reason.as_deref())
            .or_else(|| match self.cpu_reading_age_ms(now) {
                None => Some("not sampled yet"),
                Some(ms) if ms > 40_000 => Some("sampler has not reported a recent reading"),
                Some(_) => None,
            })
    }

    /// Whether this job came from a CI forge (Forgejo, GitHub, GitLab, or Gitea).
    pub(crate) fn is_ci(&self) -> bool {
        self.ci.is_some()
            || self.github_ci.is_some()
            || self.gitlab_ci.is_some()
            || self.gitea_ci.is_some()
    }

    /// Human-readable CI job kind label for diagnostics.
    pub(crate) fn ci_kind_label(&self) -> &'static str {
        if self.github_ci.is_some() {
            "GitHub CI job"
        } else if self.gitlab_ci.is_some() {
            "GitLab CI job"
        } else if self.gitea_ci.is_some() {
            "Gitea CI job"
        } else {
            "Forgejo one-job"
        }
    }

    /// Remove the private lease and raw declaration from public responses.
    pub(crate) fn public(&self) -> Self {
        let mut job = self.clone();
        job.cleaning_up = self.is_cleaning_up();
        job.phase = self.reported_phase();
        job.prior_level_series.clear();
        job.run.resumed_ms = None;
        if let Some(attempt) = &mut job.attempt {
            attempt.cpu_history = CpuHistory::default();
        }
        if job.lease.is_none()
            || matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping)
        {
            job.lease_until = 0;
        }
        job.lease = None;
        job.placement_preparation = None;
        job.placement_lease = None;
        job.lease_window_ms = None;
        job.checkpoint_workers = self.tlc_checkpoint_cpus().ok().flatten();
        job.next_steps = self.paused_report();
        job.job_file.clear();
        job.ci = None;
        job.github_ci = None;
        job.gitlab_ci = None;
        job.gitea_ci = None;
        job.ci_freeze_ready = false;
        job.forgejo_log_checked = false;
        job.forgejo_trigger_pending = false;
        job
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    /// Bounded recent container durations; missing in older state files.
    #[serde(default)]
    pub(crate) duration_history: crate::duration_history::DurationHistory,
    #[serde(default)]
    pub pool: Option<wrq_core::Pool>,
    pub ledger: Ledger,
    pub jobs: crate::jobs::Jobs,
    /// Service-level admission obstacles from the last pass, not durable policy.
    #[serde(skip)]
    pub(crate) service_waits: BTreeMap<wrq_core::JobId, String>,
    /// The Forgejo handles already placed, kept in the snapshot that holds their jobs.
    #[serde(default)]
    pub ci_handles: BTreeMap<String, CiHandle>,
    /// Runtime-enrolled elastic hosts persisted across coordinator restarts.
    #[serde(
        default,
        skip_serializing_if = "crate::enrollment::EnrolledHosts::is_empty"
    )]
    pub enrolled_hosts: crate::enrollment::EnrolledHosts,
    #[serde(
        default,
        skip_serializing_if = "crate::forge_adapter::LegacyCi::unassigned"
    )]
    pub(crate) legacy_ci: crate::forge_adapter::LegacyCi,
    /// The disk the run history uses, filled in the snapshot handed to the HTTP readers and
    /// never stored.
    #[serde(skip)]
    pub history: Option<crate::HistoryDisk>,
    /// Latest dry-run elastic group sizing targets, never stored.
    #[serde(skip)]
    pub elastic_targets: Vec<wrq_api::types::ElasticGroupTarget>,
    /// Latest read-only cached peer queues from allowlisted peer sites, never stored.
    #[serde(skip)]
    pub peer_queues: Vec<wrq_api::types::PeerQueueView>,
    /// Durable steal placeholders, accepted peer attempts, refusals, and retained completions.
    #[serde(default)]
    pub peer_executor: crate::peer_executor::PeerExecutorState,
    /// Durable owner-side stolen-job hand-over and reconnect reconciliation state.
    #[serde(default)]
    pub peer_owner: crate::peer_owner::PeerOwnerState,
}

/// A Forgejo handle that was placed: its job, and when a poll last saw it waiting (Unix ms).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiHandle {
    pub job: String,
    pub last_seen_ms: u64,
    /// The Job was evicted after a complete poll withdrew it before admission.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) poll_withdrawn: bool,
}

/// How many ended container jobs the ledger keeps: the newest by their end. The ledger is held whole
/// in memory and written whole at each save, so it is bounded; an ended model check is never
/// dropped, since its id is its content and its result is the cache.
pub(crate) const ENDED_KEPT: usize = 500;

/// Test-only override, shared with the service thread in the memory scenario.
#[cfg(test)]
pub(crate) static TEST_ENDED_KEPT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(ENDED_KEPT);

pub(crate) fn ended_kept() -> usize {
    #[cfg(test)]
    {
        TEST_ENDED_KEPT.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        ENDED_KEPT
    }
}

pub(crate) struct HostViewInput<'a> {
    pub(crate) pool: Option<&'a wrq_core::Pool>,
    pub(crate) ledger: &'a Ledger,
    pub(crate) service_waits: &'a BTreeMap<wrq_core::JobId, String>,
    pub(crate) holders: &'a [wrq_core::HolderInfo],
    pub(crate) estimate_timings: Option<&'a [wrq_core::EstimateTiming]>,
}

pub(crate) fn service_waiting_reason<'a>(
    waits: &'a BTreeMap<wrq_core::JobId, String>,
    id: &wrq_core::JobId,
    ledger_reason: Option<&str>,
    pool_host: Option<(&wrq_core::Pool, &str)>,
) -> Option<&'a str> {
    waits
        .get(id)
        .filter(|reason| {
            if reason.as_str() == crate::pool_service::SUCCESSOR_WAIT {
                !matches!(ledger_reason, Some("queue held" | "hold"))
            } else {
                match pool_host {
                    Some((pool, host)) => {
                        pool.pinned_host(id).is_none_or(|pinned| pinned == host)
                            && ledger_reason.is_none_or(is_admission)
                    }
                    None => ledger_reason.is_some_and(is_admission),
                }
            }
        })
        .map(String::as_str)
}

fn is_admission(reason: &str) -> bool {
    reason.split(';').next() == Some("admission")
}

pub(crate) fn queued_reason(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    waits: &BTreeMap<wrq_core::JobId, String>,
    job: &Job,
) -> Option<String> {
    let blocker = job.hold_text().or_else(|| {
        let id = wrq_core::JobId::new(&job.id);
        if let Some(pool) = pool {
            if pool.queue_hold().is_none() {
                // These notes apply to the job, not to one host's dry admission scan.
                let successor = crate::pool_service::SUCCESSOR_WAIT;
                if waits.get(&id).is_some_and(|reason| reason == successor) {
                    return Some(successor.into());
                }
                if let Some(build) = crate::image_admission::waiting(job) {
                    return Some(build);
                }
            }
            return waiting_for(ledger, Some(pool), &id, Some(waits));
        }
        let reason = ledger.waiting_reason(&id);
        if reason.as_deref().is_some_and(|text| !is_admission(text)) {
            return reason;
        }
        service_waiting_reason(waits, &id, reason.as_deref(), None)
            .map(str::to_owned)
            .or_else(|| crate::image_admission::waiting(job))
            .or(reason)
    });
    match (blocker, job.start_confirmation_note()) {
        (Some(blocker), Some(note)) if blocker != "admission" => Some(format!("{blocker}; {note}")),
        (blocker, note) => note.or(blocker),
    }
}

pub(crate) fn queued_memory_split(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    id: &wrq_core::JobId,
) -> Option<wrq_core::MemorySplit> {
    pool.map_or_else(
        || ledger.queued_memory_split(id),
        |pool| pool.queued_memory_split(id),
    )
}

pub(crate) fn memory_cap_for(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    job: &Job,
) -> Option<wrq_core::MemoryCap> {
    if job.tla.is_some() {
        return None;
    }
    let file = wrq_core::JobFile::parse_saved(&job.job_file).ok()?;
    let declared = file.job(&job.name).ok()?.resources.memory.bytes();
    let declared_mib = declared.div_ceil(1 << 20);
    if let Some(cap_mib) = job
        .attempt
        .as_ref()
        .map(|attempt| attempt.memory_limit.div_ceil(1 << 20))
        .or_else(|| job.admitted.as_ref().map(|admitted| admitted.memory_mib))
    {
        return (declared_mib > cap_mib).then_some(wrq_core::MemoryCap {
            declared_mib,
            cap_mib,
            pool_alternative_mib: None,
            exclusive_cpu: job
                .admitted
                .as_ref()
                .map(|admitted| admitted.pool_size.is_none()),
        });
    }
    let id = wrq_core::JobId::new(&job.id);
    if pool
        .map_or_else(
            || ledger.queued_tmpfs_memory_mib(&id),
            |pool| pool.queued_tmpfs_memory_mib(&id),
        )
        .is_some()
    {
        return None;
    }
    pool.map_or(Some(ledger), |pool| {
        job.host
            .as_ref()
            .and_then(|host| pool.hosts.get(host))
            .map(|host| &host.ledger)
    })?
    .preview_container_cap(&id, declared_mib)
}

impl HostViewInput<'_> {
    pub(crate) fn waiting_ids(&self) -> Vec<wrq_core::JobId> {
        self.pool
            .map_or_else(|| self.ledger.waiting_ids(), wrq_core::Pool::waiting_ids)
    }
}

// Zero means the placement is confirmed but no move time was recorded.
fn confirmed_reclaim_time(job: &Job, share: &wrq_core::TestsShare) -> Option<u64> {
    if share.lent || job.lent_placement_unknown {
        return None;
    }
    match &job.lent_move {
        Some(moved) => (moved.cpu_ids == share.ids).then_some(moved.at_ms),
        // Legacy staged borrowers could be reclaimed without issuing a move.
        None => job
            .lent_launch_cpus
            .as_ref()
            .filter(|ids| ids.iter().all(|id| share.ids.contains(id)))
            .map(|_| 0),
    }
}

impl State {
    /// Recover waiting metadata from Job records when opening an older ledger.
    pub(crate) fn restore_waiting_metadata(&mut self) {
        for job in self.jobs.values() {
            let id = wrq_core::JobId::new(&job.id);
            self.ledger.restore_waiting_name(&id, &job.name);
            if job.phase != Phase::Ended || job.host_lost_cpu_hold {
                let saved = std::cell::OnceCell::new();
                let mib = || *saved.get_or_init(|| job.legacy_log_reserve_mib());
                self.ledger.restore_log_reserve(&id, mib);
                if let Some(pool) = &mut self.pool {
                    pool.restore_log_reserve(&id, mib);
                }
            }
            if job.is_ci() {
                self.ledger.mark_ci(&id);
            }
            if let Some(pool) = &mut self.pool {
                pool.restore_waiting_name(&id, &job.name);
                if job.is_ci() {
                    pool.restore_ci(&id);
                }
                if matches!(job.phase, Phase::Queued | Phase::Running | Phase::Stopping) {
                    pool.update_job_source(&id, job.pool_source(self.legacy_ci.name()));
                }
            }
        }
    }

    /// Restore live pool allocations and invalidate pre-restart lent placement evidence.
    pub(crate) fn restore_pool_allocations(&mut self) -> bool {
        let mut changed = false;
        let local = self.pool.is_none().then_some((None, &mut self.ledger));
        let ledgers = self
            .pool
            .iter_mut()
            .flat_map(|pool| {
                pool.hosts
                    .iter_mut()
                    .map(|(name, host)| (Some(name.as_str()), &mut host.ledger))
            })
            .chain(local);
        for (host, ledger) in ledgers {
            let mut reclaimed = BTreeMap::new();
            for admission in ledger.running().iter().chain(ledger.frozen()) {
                let Some(share) = &admission.tests_pool else {
                    continue;
                };
                let Some(job) = self.jobs.get_mut(&admission.id.to_string()) else {
                    continue;
                };
                if !matches!(job.phase, Phase::Running | Phase::Stopping)
                    || host.is_some_and(|name| job.host.as_deref() != Some(name))
                {
                    continue;
                }
                // The engine may have applied a move after the last saved result.
                // Keep the historical move, but don't trust it until a move succeeds here.
                if share.lent && job.lent_move.is_some() {
                    job.pool_placement_stale
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if let Some(at) = confirmed_reclaim_time(job, share) {
                    reclaimed.insert(admission.id.clone(), (at > 0).then_some(at));
                }
                if let Some(admitted) = &mut job.admitted {
                    if admitted.pool_lent != share.lent {
                        admitted.pool_lent = share.lent;
                        changed = true;
                    }
                }
            }
            changed |= ledger.restore_reclaimed_load_freeze(&reclaimed);
        }
        changed
    }

    /// Last 20 recorded container durations for this job name, oldest first.
    #[must_use]
    pub fn recent_durations(&self, name: &str) -> &[std::time::Duration] {
        self.duration_history.recent_durations(name)
    }

    pub(crate) fn host_view_input(&self) -> HostViewInput<'_> {
        HostViewInput {
            pool: self.pool.as_ref(),
            ledger: &self.ledger,
            service_waits: &self.service_waits,
            holders: &[],
            estimate_timings: None,
        }
    }

    fn job_holds_running_reservation(&self, job: &Job, host: Option<&str>) -> bool {
        host.is_none_or(|name| job.host.as_deref() == Some(name))
            && (matches!(job.phase, Phase::Running | Phase::Stopping)
                || (job.phase == Phase::Ended
                    && (job.host_lost_cpu_hold || self.retains_lost_load_hold(job))))
    }

    /// Release single-host active ledger entries (running or frozen) with no live owning job.
    pub(crate) fn reap_orphaned_ledger_entries(&mut self) -> bool {
        let orphans: Vec<wrq_core::JobId> = self
            .ledger
            .running()
            .iter()
            .chain(self.ledger.frozen())
            .filter(|admission| {
                let key = admission.id.to_string();
                !self
                    .jobs
                    .get(&key)
                    .is_some_and(|job| self.job_holds_running_reservation(job, None))
            })
            .map(|admission| admission.id.clone())
            .collect();
        let mut reaped = false;
        for id in orphans {
            eprintln!("wrq: releasing orphaned running reservation {id}");
            reaped |= self.ledger.finish(&id);
        }
        reaped
    }

    fn pool_reservation_is_live(
        &self,
        pool: &wrq_core::Pool,
        key: &str,
        host: Option<&str>,
    ) -> bool {
        self.jobs
            .get(key)
            .is_some_and(|job| self.job_holds_running_reservation(job, host))
            || key
                .strip_prefix("steal:")
                .and_then(|pid| self.peer_executor.placeholders.get(pid))
                .is_some_and(|placeholder| {
                    host.is_none_or(|name| placeholder.host == name)
                        && placeholder.stage.holds_capacity()
                })
            || key
                .strip_prefix("!lost:")
                .and_then(|attempt| pool.retired_placements.get(attempt))
                .is_some_and(|retired| host.is_none_or(|name| retired.host == name))
    }

    /// Release pool host active ledger entries (running or frozen) with no live job, steal
    /// placeholder, or retired placement on that host.
    pub(crate) fn reap_orphaned_pool_entries(&mut self) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        let mut orphans = Vec::new();
        for (name, host) in &pool.hosts {
            let active = host.ledger.running().iter().chain(host.ledger.frozen());
            for admission in active {
                let key = admission.id.to_string();
                if !self.pool_reservation_is_live(pool, &key, Some(name)) {
                    let keep_pool_queue = self.pool_reservation_is_live(pool, &key, None)
                        || self
                            .jobs
                            .get(&key)
                            .is_some_and(|job| job.phase == Phase::Queued);
                    orphans.push((name.clone(), admission.id.clone(), keep_pool_queue));
                }
            }
        }
        if orphans.is_empty() {
            return false;
        }
        let pool = self.pool.as_mut().expect("pool checked above");
        let mut reaped = false;
        for (name, id, keep_pool_queue) in orphans {
            eprintln!("wrq: host {name}: releasing orphaned running reservation {id}");
            if let Some(host) = pool.hosts.get_mut(&name) {
                reaped |= host.ledger.finish(&id);
            }
            if !keep_pool_queue {
                pool.finish(&id);
            }
        }
        reaped
    }

    /// Drop the oldest ended container jobs beyond `keep`; how many went.
    pub(crate) fn forget_ended_beyond(
        &mut self,
        keep: usize,
        root: Option<&std::path::Path>,
    ) -> usize {
        let active_ids: std::collections::HashSet<String> = self
            .ledger
            .running()
            .iter()
            .chain(self.ledger.frozen())
            .map(|a| a.id.to_string())
            .chain(self.pool.iter().flat_map(|pool| {
                pool.hosts.values().flat_map(|host| {
                    host.ledger
                        .running()
                        .iter()
                        .chain(host.ledger.frozen())
                        .map(|a| a.id.to_string())
                })
            }))
            .collect();
        let mut ended: Vec<(u64, &str)> = self
            .jobs
            .values()
            .filter(|job| {
                job.phase == Phase::Ended
                    && job.tla.is_none()
                    && !job.host_lost_cpu_hold
                    && !self.retains_lost_load_hold(job)
                    && !active_ids.contains(&job.id)
            })
            .map(|job| (job.ended_ms.unwrap_or(0), job.id.as_str()))
            .collect();
        let Some(surplus) = ended.len().checked_sub(keep).filter(|n| *n > 0) else {
            return 0;
        };
        ended.sort_unstable();
        let old: Vec<String> = ended
            .into_iter()
            .take(surplus)
            .filter(|(_, id)| {
                // Do not discard the coordinator's proof before the local directory expires.
                self.pool.is_some()
                    || root.is_none_or(|root| {
                        let job = &self.jobs[*id];
                        let numbers = job
                            .attempts
                            .iter()
                            .map(|row| u64::from(row.attempt))
                            .chain([job.attempt_number]);
                        !numbers
                            .map(|n| root.join("attempts").join(job.attempt_id_at(n)))
                            .any(|path| !matches!(path.try_exists(), Ok(false)))
                    })
            })
            .map(|(_, id)| id.to_owned())
            .collect();
        let forgotten = old.len();
        let withdrawn: std::collections::BTreeSet<_> = old
            .into_iter()
            .filter(|id| {
                self.jobs
                    .remove(id)
                    .is_some_and(|job| job.forgejo_poll_withdrawn)
            })
            .collect();
        if !withdrawn.is_empty() {
            for handle in self.ci_handles.values_mut() {
                handle.poll_withdrawn |= withdrawn.contains(&handle.job);
            }
        }
        forgotten
    }

    pub(crate) fn waiting_ids(&self) -> Vec<wrq_core::JobId> {
        self.host_view_input().waiting_ids()
    }

    /// What a waiting job cannot get yet: the ledger's reason on a single host, and on a pool
    /// the reason on each host that has one.
    pub(crate) fn waiting_for(&self, id: &wrq_core::JobId) -> Option<String> {
        waiting_for(&self.ledger, self.pool.as_ref(), id, None)
    }

    pub(crate) fn queued_reason(&self, job: &Job) -> Option<String> {
        queued_reason(&self.ledger, self.pool.as_ref(), &self.service_waits, job)
    }

    pub(crate) fn queued_tmpfs_memory_mib(&self, job: &Job) -> Option<u64> {
        let id = wrq_core::JobId::new(&job.id);
        self.pool.as_ref().map_or_else(
            || self.ledger.queued_tmpfs_memory_mib(&id),
            |pool| pool.queued_tmpfs_memory_mib(&id),
        )
    }

    /// What the host's container memory cap did to `job`: `None` for a TLA or Quint job, a job within
    /// the cap and a host without one. A job that started keeps the limit it started with, so a
    /// reload of the cap does not rewrite what it ran under.
    pub(crate) fn memory_cap(&self, job: &Job) -> Option<wrq_core::MemoryCap> {
        memory_cap_for(&self.ledger, self.pool.as_ref(), job)
    }

    pub(crate) fn withdraw(&mut self, id: &wrq_core::JobId) {
        if let Some(pool) = &mut self.pool {
            pool.withdraw(id);
        } else {
            self.ledger.withdraw(id);
        }
    }

    /// A terminal host-lost job still owns its load hold until runner cleanup is confirmed.
    pub(crate) fn retains_lost_load_hold(&self, job: &Job) -> bool {
        job.contact == wrq_core::JobContact::HostLost
            && self
                .pool
                .as_ref()
                .and_then(|pool| pool.hosts.get(job.host.as_deref()?))
                .is_some_and(|host| {
                    host.ledger
                        .load_frozen_pct(&wrq_core::JobId::new(&job.id))
                        .is_some()
                })
    }

    pub(crate) fn finish(&mut self, id: &wrq_core::JobId) {
        if let Some(pool) = &mut self.pool {
            pool.finish(id);
        } else if self.ledger.finish(id) {
            self.ledger.record_overbooking(crate::service::now());
        }
    }

    /// Hold a waiting job, wherever the queue is.
    pub(crate) fn hold(&mut self, id: &wrq_core::JobId, held: bool) -> bool {
        match (&mut self.pool, held) {
            (Some(pool), true) => pool.hold(id),
            (Some(pool), false) => pool.release(id),
            (None, true) => self.ledger.hold(id),
            (None, false) => self.ledger.release(id),
        }
    }

    /// The hold of the whole queue, wherever the queue is.
    pub(crate) fn queue_hold(&self) -> Option<&wrq_core::QueueHold> {
        self.pool
            .as_ref()
            .map_or_else(|| self.ledger.queue_hold(), wrq_core::Pool::queue_hold)
    }

    /// Hold the whole queue (`Some`) or release it (`None`).
    pub(crate) fn set_queue_hold(&mut self, hold: Option<wrq_core::QueueHold>) {
        self.ledger.deploy_hold_limit_minutes = None;
        match (&mut self.pool, hold) {
            (Some(pool), Some(hold)) => pool.hold_queue(hold),
            (Some(pool), None) => drop(pool.release_queue()),
            (None, Some(hold)) => self.ledger.hold_queue(hold),
            (None, None) => drop(self.ledger.release_queue()),
        }
    }

    /// Freeze (or ask to unfreeze) a job on the host that runs it.
    pub(crate) fn freeze(&mut self, id: &wrq_core::JobId, frozen: bool) -> bool {
        match (&mut self.pool, frozen) {
            (Some(pool), true) => pool.freeze(id),
            (Some(pool), false) => pool.unfreeze(id),
            (None, true) => self.ledger.freeze_pending(id),
            (None, false) => self.ledger.unfreeze(id),
        }
    }

    /// The jobs that took their CPUs again.
    pub(crate) fn thaw_ready(&mut self) -> Vec<wrq_core::JobId> {
        self.pool
            .as_mut()
            .map_or_else(|| self.ledger.thaw_ready(), wrq_core::Pool::thaw_ready)
    }

    pub(crate) fn reprioritize(&mut self, id: &wrq_core::JobId, priority: i32) -> bool {
        self.pool.as_mut().map_or_else(
            || self.ledger.reprioritize(id, priority),
            |pool| pool.reprioritize(id, priority),
        )
    }
}

pub(crate) fn image_reports(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    host: &str,
) -> std::collections::BTreeMap<String, wrq_core::ImageReport> {
    let mut reports = std::collections::BTreeMap::new();
    if let Some(report) = &ledger.image_report {
        reports.insert(host.to_owned(), report.clone());
    }
    if let Some(pool) = pool {
        reports.extend(
            pool.hosts
                .iter()
                .filter_map(|(name, host)| Some((name.clone(), host.ledger.image_report.clone()?))),
        );
    }
    reports
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Response {
    pub version: u32,
    pub jobs: Vec<Job>,
    /// Age of the queue snapshot used for `ls`, in milliseconds; absent on older coordinators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_age_ms: Option<u64>,
    /// Counts by phase before the HTTP status list is bounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_counts: Option<std::collections::BTreeMap<String, u64>>,
    /// Status omitted level series; full progress remains available through the job page.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Number of jobs omitted from a bounded status response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted: Option<usize>,
    /// Cursor for the next page of a bounded HTTP job list, when more jobs remain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    pub logs: Vec<LogLine>,
    pub cursor: u64,
    pub progress: String,
    pub error: Option<String>,
    pub code: u8,
    #[serde(default)]
    pub tla_policy: Option<wrq_core::TlaPolicy>,
    /// The answer to `runs`.
    #[serde(default)]
    pub runs: Option<crate::RunList>,
    /// The answer to `series`.
    #[serde(default)]
    pub series: Option<crate::RunSeries>,
    /// Set while the service reconciles its running jobs with Docker after a start: the number it
    /// checks. The jobs listed are then the ledger's, not yet checked.
    #[serde(default)]
    pub recovering: Option<usize>,
    /// Running attempts checked so far during recovery; absent on older runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_checked: Option<usize>,
    /// The hold of the whole queue, when one is in force: on `queue-hold`, `queue-release`, `ls`
    /// and `status`.
    #[serde(default)]
    pub queue_hold: Option<wrq_core::QueueHold>,
    /// What a restart waits for: the answer to `queue-status`.
    #[serde(default)]
    pub drain: Option<crate::drain_view::DrainView>,
    /// The queue head's waiting reason, with a line for each reported host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_waiting: Option<String>,
    /// The queue head's declared memory and tmpfs reservation, when it has tmpfs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_memory_split: Option<wrq_core::MemorySplit>,
    /// Dry-run sizing targets for configured `[[elastic]]` groups, when any exist.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elastic_targets: Vec<wrq_api::types::ElasticGroupTarget>,
    /// The answer to `reload`: the version the service switches to once it has replied, if the
    /// volume holds a newer one.
    #[serde(default)]
    pub switching_to: Option<String>,
    /// The answer to `version`: the version the service runs, as its directory in the volume names
    /// it (the crate version for the build in the image).
    #[serde(default)]
    pub runner_version: Option<String>,
    /// Image inventory and sweep report by host, on `status` and `version`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub image_reports: std::collections::BTreeMap<String, wrq_core::ImageReport>,
    /// The answer to `version`: what the runner process uses of its own.
    #[serde(default)]
    pub runner_usage: Option<crate::OwnUsage>,
    /// CPU time for the coordinator process and its sampled threads, on Linux.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_cpu: Option<crate::ThreadCpuReport>,
    /// Process-lifetime HTTP handler costs by route template and status class, highest CPU first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_route_costs: Option<Vec<wrq_api::types::HttpRouteCost>>,
    /// Latest complete coordinator usage minute from the metric store, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_usage_minute: Option<wrq_api::types::RunnerUsageMinute>,
    /// The answer to `version`: the sha256 of the client binary `GET /download/wrq` serves, which
    /// `wrq version --runner` compares with the client's own (nothing when there is no binary).
    #[serde(default)]
    pub runner_sha256: Option<String>,
    /// The runner-selected client binary's path inside the runner container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_client_path: Option<String>,
    /// Present and true when the service and its launcher support cooperative handover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<bool>,
    /// Last observed Forgejo repository lookup status, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forgejo_status: Option<String>,
    /// The version directories in the runner's volume.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_versions: Option<Vec<crate::RunnerVersion>>,
    /// Why version pruning is skipped, when the launcher protocol is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_pruning: Option<String>,
    /// Host answering an image inventory or plan request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Docker context and container for a pool host, on `pool-runner-address`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_runner_address: Option<[String; 2]>,
    /// Runner-local image pruning preview, on `images-plan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_plan: Option<wrq_runner::ImagePrunePreview>,
    /// Read-only inventory of potentially orphaned images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_inventory: Option<String>,
    /// Result of guarded unlabelled image adoption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopt_report: Option<wrq_runner::AdoptReport>,
    /// Eligible identities and policy captured by the inventory preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption_preview: Option<wrq_runner::AdoptionPreview>,
}
