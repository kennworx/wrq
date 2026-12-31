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

mod job;
pub use job::{Admitted, ClientWaiting, ForgeSource, Job, JobReference, LentMove, Resume};
mod attempt;
mod job_state;
pub use attempt::{AttemptStatus, ResourceSample};
pub(crate) use attempt::{CpuHistory, ATTEMPT_CLEANUP_PENDING};
mod progress;
use progress::{confirmed_reclaim_time, waiting_for};
pub(crate) use progress::{
    memory_cap_for, queued_memory_split, queued_reason, service_waiting_reason, HostViewInput,
};
pub use progress::{DiskUse, Progress, Workers};
mod state;
pub(crate) use state::{ended_kept, image_reports};
pub use state::{CiHandle, State};
#[cfg(test)]
pub(crate) use state::{ENDED_KEPT, TEST_ENDED_KEPT};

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
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub id: String,
    pub source: Source,
    pub job_file: String,
    /// Manager-only declaration carried separately from legacy-compatible TOML.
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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "lease_window",
        with = "optional_duration_millis"
    )]
    pub lease_window_ms: Option<u64>,
    #[serde(default)]
    pub tla: Option<wrq_core::TlaInput>,
    /// Optional expected canonical source tree SHA-256 (`sha256:<64-hex>`) enforced on upload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_source_sha256: Option<String>,
}

/// Encode optional durations without losing their millisecond precision.
mod optional_duration_millis {
    use serde::{de::Error as _, Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
    pub(super) fn serialize<S: Serializer>(
        value: &Option<u64>,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        value
            .map(|ms| wrq_core::duration_text::format(Duration::from_millis(ms)))
            .serialize(output)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<Option<u64>, D::Error> {
        Option::<String>::deserialize(input)?
            .map(|text| {
                wrq_core::duration_text::parse_millis(&text)
                    .ok_or_else(|| D::Error::custom("expected a whole-millisecond duration"))
            })
            .transpose()
    }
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
