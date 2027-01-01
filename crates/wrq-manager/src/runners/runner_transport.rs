//! Versioned runner requests and replies over QUIC or Docker-context exec.
//! The pool chooses the transport when it registers each runner.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Seek, Write},
    process::{Command, Stdio},
};
use wrq_runner::{Attempt, LogLine};

/// A valid job-id-shaped sentinel accepted by older runners before verb dispatch.
pub(crate) const ADOPT_IMAGE_ID: &str = "images";
pub(crate) const CPU_LOAD: &str = "runner-cpu-load";
pub(crate) const LOAD_FREEZE: &str = "runner-load-freeze";
pub(crate) const LOAD_THAW: &str = "runner-load-thaw";
pub(crate) const MOVE_CPUSET: &str = "runner-move-cpuset";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PlacementMove {
    pub instance: String,
    pub generation: u64,
    pub cpus: Vec<u32>,
    #[serde(default)]
    pub lent: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PlacementGrant {
    pub instance: String,
    #[serde(rename = "deadline", with = "wrq_core::utc_millis")]
    pub deadline_ms: u64,
}

pub(crate) const LEASED_START: &str = "runner-settlement-leased-start";
pub(crate) const PLACEMENT_PREPARE: &str = "runner-placement-prepare";
pub(crate) const PLACEMENT_LAUNCH: &str = "runner-placement-launch";
pub(crate) const PLACEMENT_RENEW: &str = "runner-placement-renew";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AttemptVersion {
    pub instance: String,
    #[serde(flatten)]
    pub stamp: Option<AttemptStamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AttemptStamp {
    #[serde(rename = "updated_at", with = "wrq_core::utc_millis")]
    pub updated_ms: u64,
    pub log_count: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RunnerRequest {
    pub version: u32,
    pub verb: String,
    pub id: String,
    pub job: Option<crate::Job>,
    /// Private launch-only credential. Never part of a stored or public job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) forge_bootstrap: Option<crate::forgejo_job::SecretBytes>,
    /// Separate field so an older daemon cannot start a persistent identity without `--once`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) leased_bootstrap: Option<crate::forgejo_job::SecretBytes>,
    pub archive: Option<String>,
    pub after: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_reservation: Option<String>,
    /// The last level fact sequence the coordinator stored; the reply holds only newer facts.
    #[serde(default)]
    pub acknowledged: u64,
    pub admission: Option<wrq_core::Admission>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<wrq_runner::PreparedImages>,
    #[serde(default)]
    pub build_cursors: crate::build_log::Cursors,
    pub size: Option<wrq_core::SizeSpec>,
    #[serde(default)]
    pub checkpoint_refs: BTreeSet<String>,
    #[serde(default)]
    pub retired_attempts: BTreeSet<String>,
    #[serde(default)]
    pub live_attempts: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub cached_attempts: BTreeMap<String, AttemptVersion>,
    /// Additional image references protected by the host configuration.
    #[serde(default)]
    pub protected_images: Vec<String>,
    /// Image identities selected by the client for guarded adoption.
    #[serde(default)]
    pub image_ids: Vec<String>,
    /// Host that must execute a guarded image adoption.
    #[serde(default)]
    pub expected_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_dispatch_instance: Option<String>,
    /// Optional ledger deadline for reporting; not a launch clock.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "start_confirm_deadline",
        with = "wrq_core::utc_millis::optional"
    )]
    pub start_confirm_deadline_ms: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "start_confirm_window",
        with = "wrq_core::duration_text::optional_seconds"
    )]
    pub start_confirm_window_secs: Option<u64>,
    /// The runner selected for the original grant; required for close and starts with a confirmation window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_confirmation_instance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_prepare_instance: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "placement_prepare_until",
        with = "wrq_core::utc_millis::optional"
    )]
    pub placement_prepare_until_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_grant: Option<PlacementGrant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_cleanup: Option<PlacementGrant>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled_history: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retention_refresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freeze_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_move: Option<PlacementMove>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_lent_create: bool,
    /// Minimum image age in seconds.
    #[serde(default)]
    pub min_age_s: u64,
    /// Include Docker-reported dangling images.
    #[serde(default)]
    pub dangling: bool,
    /// Last `runner-retain` coverage, absent on manager restart.
    #[serde(default)]
    pub coverage: Option<wrq_runner::Coverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_coverage: Option<wrq_runner::ClaimToken>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub retained_claims: BTreeMap<String, wrq_runner::ClaimToken>,
    /// Target version name for `runner-stage-update`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_version: Option<String>,
    /// Base64-encoded verified `wrqd` release `.tar.gz` bundle for `runner-stage-update`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_bundle: Option<String>,
    /// Resolved queued build keys from the coordinator for standalone-runner image sweep.
    /// `None` means unresolved or omitted (runner fails closed and keeps `wrq-build` images).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep_build_keys: Option<BTreeSet<String>>,
}

pub(crate) const FENCED_START: &str = "runner-fenced-start";
pub(crate) const FENCED_CHECK: &str = "runner-fenced-image-check";
pub(crate) const MODEL_START: &str = "runner-model-start";
pub(crate) const CLOSE_START: &str = "runner-close-start";
pub(crate) const CLAIMED_START: &str = "runner-claimed-start";
pub(crate) const FENCED_CLAIMED_START: &str = "runner-fenced-claimed-start";
pub(crate) const STAGE_UPDATE: &str = "runner-stage-update";
pub(crate) const RUNNER_RESTART: &str = "runner-restart";

impl RunnerRequest {
    pub(crate) fn bind_image_reservation(&mut self, epoch: Option<String>) {
        if epoch.is_some() {
            self.verb = if self.verb == "runner-start" {
                FENCED_START
            } else {
                FENCED_CHECK
            }
            .into();
            self.image_reservation = epoch;
        }
    }

    /// Restore the stable job ID for provenance from the wire-compatible image probe.
    pub(crate) fn image_probe_job(&self) -> Result<crate::Job> {
        let mut job = self
            .job
            .clone()
            .context("runner-image-check requires job")?;
        if job.id == self.id && job.attempt_number != 0 {
            let suffix = format!("-{}", job.attempt_number);
            let stable = self
                .id
                .strip_suffix(&suffix)
                .context("runner image check attempt id mismatch")?;
            crate::manager::valid_id(stable)?;
            job.id = stable.to_owned();
        }
        ensure!(
            job.attempt_id() == self.id,
            "runner image check attempt id mismatch"
        );
        Ok(job)
    }

    /// Legacy ordinary starts opt into stale-claim refusal with runner-bound readiness.
    pub(crate) fn prepared_start_owner(&self) -> Option<&str> {
        if matches!(self.verb.as_str(), "runner-start" | FENCED_START)
            && self.job.as_ref().is_some_and(|job| {
                !job.is_ci()
                    && job.tla.is_none()
                    && !job.id.starts_with(crate::version_build::PREFIX)
            })
        {
            self.images.as_ref()?.prepared_by.as_deref()
        } else {
            None
        }
    }

    pub(crate) fn new(verb: &str, id: &str) -> Self {
        Self {
            version: wrq_core::PROTOCOL_VERSION,
            verb: verb.into(),
            id: if matches!(
                verb,
                "runner-adopt-unlabelled"
                    | "runner-adopt-unlabelled-host"
                    | "runner-images-inventory"
            ) {
                ADOPT_IMAGE_ID.into()
            } else {
                id.into()
            },
            job: None,
            forge_bootstrap: None,
            leased_bootstrap: None,
            archive: None,
            after: 0,
            image_reservation: None,
            acknowledged: 0,
            admission: None,
            images: None,
            build_cursors: Default::default(),
            size: None,
            checkpoint_refs: BTreeSet::new(),
            retired_attempts: BTreeSet::new(),
            live_attempts: BTreeSet::new(),
            cached_attempts: BTreeMap::new(),
            protected_images: Vec::new(),
            image_ids: Vec::new(),
            expected_host: None,
            model_dispatch_instance: None,
            start_confirm_deadline_ms: None,
            start_confirm_window_secs: None,
            start_confirmation_instance: None,
            placement_prepare_instance: None,
            placement_prepare_until_ms: None,
            placement_grant: None,
            placement_cleanup: None,
            settled_history: false,
            retention_refresh: false,
            freeze_revision: None,
            placement_move: None,
            check_lent_create: false,
            min_age_s: 0,
            dangling: false,
            coverage: None,
            claim_coverage: None,
            retained_claims: Default::default(),
            update_version: None,
            update_bundle: None,
            sweep_build_keys: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClosedStart {
    NotStarted,
    Running,
    FinishedAndCleanedUp,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct RunnerReply {
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// Set when the runner's container-engine polling has stalled past its threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_stalled_secs: Option<u64>,
    pub version: u32,
    pub attempt: Option<Attempt>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_accepted: bool,
    /// Set only by the coordinator's sole dispatch call, never by a wire reply.
    #[serde(skip)]
    pub model_dispatch_refused: bool,
    /// Set only when the original prepared start proves it was not accepted.
    #[serde(skip)]
    pub prepared_start_refused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_check: Option<crate::image_admission::Check>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_report: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub build_records: crate::build_log::Batches,
    pub logs: Vec<LogLine>,
    pub cursor: u64,
    pub volumes: BTreeSet<String>,
    pub error: Option<String>,
    pub safe_to_release: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_never_started: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub model_dispatch_fence: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_confirmation_fence: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_start: Option<ClosedStart>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_lease: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_settlement: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_prepare_launch: bool,
    /// This runner also accepts coordinator-issued fenced successors.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_successors: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_prepared: bool,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "placement_stopped_at",
        with = "wrq_core::utc_millis::optional"
    )]
    pub placement_stop_ms: Option<u64>,
    /// Exact ended attempt still cleaning up; not proof of settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_cleaning_up: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "placement_deadline",
        with = "wrq_core::utc_millis::optional"
    )]
    pub placement_deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub placement_cleaned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lent_create_settled: bool,
    pub expired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_version: Option<AttemptVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_attempt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_attempts: Vec<String>,
    #[serde(default)]
    pub log_state: Option<crate::historical_cache::Remote>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_coverage: Option<wrq_runner::ClaimToken>,
    /// Runner instance and highest start number.
    #[serde(default)]
    pub coverage: Option<wrq_runner::Coverage>,
    /// On engine failure `volumes` is empty; keep the last inventory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volumes_error: Option<String>,
    /// Running `wrq` version reported by this runner in `runner-info`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_version: Option<String>,
    /// Free space on writable filesystems. Older runners have no disk guard.
    #[serde(default)]
    pub disk: Vec<wrq_core::DiskSpace>,
    /// Last state volume scan, absent before measurement or on older runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_volume: Option<wrq_core::StateVolumeSize>,
    /// Last image sweep report, when available on this runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_report: Option<wrq_core::ImageReport>,
    /// Latest device-write reading; absent for unconfigured or older runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_writes: Option<wrq_core::DiskWriteReading>,
    /// Latest host CPU pressure; absent for unsupported or older runners.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_pressure: Option<wrq_core::CpuPressure>,
    #[serde(default, skip_serializing_if = "wrq_core::CpuLoads::is_empty")]
    pub cpu_loads: wrq_core::CpuLoads,
    /// Age of the runner's load window at reply construction, without comparing host clocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_load_age: Option<std::time::Duration>,
    #[serde(skip)]
    pub cpu_load_requested: Option<std::time::Instant>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unfreeze_ack: bool,
    /// Topology discovered at runner startup, absent on older runners.
    #[serde(default)]
    pub topology: Option<wrq_core::CpuTopology>,
    /// Effective log retention policy; absent on older runners.
    #[serde(default)]
    pub retention_policy: Option<crate::historical_log::RetentionPolicy>,
    /// Build-log age advertised by image-check replies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_retention_age_secs: Option<u64>,
    /// Runner-local image retention preview.
    #[serde(default)]
    pub image_plan: Option<wrq_runner::ImagePrunePreview>,
    /// Version tags selected by the runner for a fenced prune.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_ids: Vec<String>,
    /// Structured inventory of the runner's images.
    #[serde(default)]
    pub image_inventory: Option<wrq_runner::ImageInventory>,
    /// Result of guarded unlabelled image removal.
    #[serde(default)]
    pub adopt_report: Option<wrq_runner::AdoptReport>,
}

impl RunnerReply {
    /// Older replies name the host only on the attempt.
    pub(crate) fn named_host(&self) -> Option<&str> {
        self.host
            .as_deref()
            .or_else(|| self.attempt.as_ref().map(|attempt| attempt.host.as_str()))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct RunnerFault {
    pub message: String,
    pub safe_to_release: bool,
    /// The original start request returned a refusal, rather than a later absence report.
    pub start_refused: bool,
    /// The host the replying runner named, when a runner replied at all.
    pub host: Option<String>,
    pub instance: Option<String>,
    /// Set when the replying runner's container-engine polling has stalled.
    pub engine_stalled_secs: Option<u64>,
}

/// The existing Docker-context exec transport for the generated runner client.
#[derive(Clone)]
pub struct Remote {
    /// Docker context for the selected host.
    pub context: String,
    /// Name of the runner container on that host.
    pub container: String,
}

impl From<&wrq_core::PoolHost> for Remote {
    fn from(host: &wrq_core::PoolHost) -> Self {
        Self {
            context: host.context.clone(),
            container: host.container.clone(),
        }
    }
}

/// The transport selected for one pool runner.
pub(crate) trait RunnerClient: Send + Sync {
    /// Send one request and read the reply; a reply that carries an error is a [`RunnerFault`].
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply>;

    /// A persistent link is known to be down. On-demand transports have no such signal.
    fn disconnected(&self) -> bool {
        false
    }

    fn inventory_changes(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        None
    }

    /// Connected runners can supply load without a separate RPC or contact update.
    fn load_stream(&self) -> Option<crate::runner_quic::load::Inbox> {
        None
    }

    /// Read job logs along with whether the replying runner reported responsive engine polling.
    fn logs_checked(&self, job: &crate::Job, after: u64) -> Result<(wrq_runner::LogPage, bool)> {
        let mut request = RunnerRequest::new("runner-logs", &job.attempt_id());
        request.after = after;
        request.settled_history = job.settled_lease_history();
        let reply = self.call(&request).map_err(|error| {
            error
                .downcast::<RunnerFault>()
                .unwrap_or_else(|error| RunnerFault {
                    message: error.to_string(),
                    safe_to_release: false,
                    start_refused: false,
                    host: None,
                    instance: None,
                    engine_stalled_secs: None,
                })
        })?;
        // An older runner names no host on a log page; a runner that names another is refused.
        if reply.host.is_some() && reply.host != job.host {
            return Err(RunnerFault {
                message: "runner host does not match placement".into(),
                safe_to_release: false,
                start_refused: false,
                host: reply.host,
                instance: reply.instance,
                engine_stalled_secs: reply.engine_stalled_secs,
            }
            .into());
        }
        Ok((
            wrq_runner::LogPage {
                lines: reply.logs,
                cursor: reply.cursor,
            },
            reply.engine_stalled_secs.is_none(),
        ))
    }
}

/// One runner per host, by host name.
pub(crate) type Runners = BTreeMap<String, std::sync::Arc<dyn RunnerClient>>;

impl RunnerClient for Remote {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        decode_runner_reply(request, self.exchange(request))
    }
}

/// Routes requests only over the runner's authenticated LAN or Iroh connection.
pub(crate) struct QuicRemote {
    pub host: String,
    pub hub: std::sync::Arc<crate::runner_quic::QuicRunnerHub>,
}

impl RunnerClient for QuicRemote {
    fn disconnected(&self) -> bool {
        !self.hub.is_connected(&self.host)
    }

    fn inventory_changes(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        self.hub.inventory_changes(&self.host)
    }

    fn load_stream(&self) -> Option<crate::runner_quic::load::Inbox> {
        self.hub.load_stream(&self.host)
    }

    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let payload = serde_json::to_vec(request)?;
        decode_runner_reply(request, self.hub.exchange_blocking(&self.host, payload))
    }
}

fn decode_runner_reply(request: &RunnerRequest, raw: Result<Vec<u8>>) -> Result<RunnerReply> {
    let receive = || -> Result<RunnerReply> { Ok(serde_json::from_slice(&raw?)?) };
    let reply = if request.verb == crate::base_prune::CLEAR_INTAKE {
        receive()
            .context("intake clearance outcome unknown: verify the engine record before retrying")?
    } else {
        receive()?
    };
    ensure!(
        wrq_core::accepts(reply.version),
        "protocol mismatch: coordinator {}, runner {}; update the {} to protocol {}",
        wrq_core::PROTOCOL_VERSION,
        reply.version,
        if reply.version > wrq_core::PROTOCOL_VERSION {
            "coordinator"
        } else {
            "runner"
        },
        reply.version.max(wrq_core::PROTOCOL_VERSION)
    );
    runner_result(&request.verb, reply)
}

impl Remote {
    fn exchange(&self, request: &RunnerRequest) -> Result<Vec<u8>> {
        use crate::base_prune::{ACK, APPLY, CLEAR, CLEAR_INTAKE, PLAN, SELECT};
        let control = crate::runner_image_fence::control(&request.verb)
            || matches!(
                request.verb.as_str(),
                SELECT | APPLY | ACK | CLEAR | CLEAR_INTAKE
            );
        let image_check = matches!(request.verb.as_str(), "runner-image-check" | FENCED_CHECK);
        let image_check_deadline;
        let mut command = Command::new("timeout");
        command.args(control.then_some("--kill-after=1")).args([
            if request.verb == CLEAR_INTAKE {
                // Three Docker reads of at most 30 seconds, plus exec and reply overhead.
                "120"
            } else if request.verb == STAGE_UPDATE {
                "60"
            } else if request.verb == crate::image_build_stop::RUNNER_STOP {
                "30"
            } else if request.verb == CPU_LOAD {
                "2"
            } else if image_check
                || matches!(
                    request.verb.as_str(),
                    "runner-start"
                        | MODEL_START
                        | PLACEMENT_PREPARE
                        | PLACEMENT_LAUNCH
                        | FENCED_START
                        | CLAIMED_START
                        | FENCED_CLAIMED_START
                        | "runner-cancel"
                        | "runner-retain"
                        | "runner-freeze"
                        | "runner-unfreeze"
                        | LOAD_FREEZE
                        | LOAD_THAW
                        | "runner-pause"
                        | MOVE_CPUSET
                        | "runner-adopt-unlabelled"
                        | "runner-adopt-unlabelled-host"
                        | "runner-images-inventory"
                        | PLAN
                        | SELECT
                        | APPLY
                )
            {
                if image_check {
                    // Keep the readiness and overhead allowance when a Ready check must
                    // then claim the project name, including on a follow-up without an archive.
                    image_check_deadline =
                        (600 + wrq_runner::PROJECT_CLAIM_DOCKER_SECS).to_string();
                    &image_check_deadline
                } else {
                    "600"
                }
            } else {
                "5"
            },
            "docker",
            "--context",
            &self.context,
            "exec",
            "-i",
            &self.container,
            "wrq",
            "vm",
            &request.verb,
        ]);
        let output = if control {
            fence_output(&mut command, request)?
        } else {
            upload_output(&mut command, request)?
        };
        ensure!(
            output.status.success(),
            "runner transport {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    }
}

impl wrq_api::runner::client::Transport for Remote {
    async fn send(
        &self,
        request: axum::http::Request<axum::body::Bytes>,
    ) -> std::result::Result<
        axum::http::Response<wrq_api::runner::client::ByteStream>,
        wrq_api::runner::client::TransportError,
    > {
        use wrq_api::runner::client::{ByteStream, TransportError};
        let exec = self.clone();
        let bytes = tokio::task::spawn_blocking(move || exec.exchange_generated(&request))
            .await
            .map_err(TransportError::new)?
            .map_err(|error| TransportError::new(error.into_boxed_dyn_error()))?;
        let body: ByteStream = Box::pin(tokio_stream::once(Ok(bytes.into())));
        Ok(axum::http::Response::new(body))
    }
}

impl Remote {
    // The HTTP request is only a generated frame; no HTTP connection is opened.
    fn exchange_generated(
        &self,
        request: &axum::http::Request<axum::body::Bytes>,
    ) -> Result<Vec<u8>> {
        let wire: RunnerRequest = serde_json::from_slice(request.body())?;
        ensure!(
            request.method() == axum::http::Method::POST
                && request
                    .uri()
                    .path()
                    .strip_prefix("/api/v1/runner/")
                    .is_some_and(|route| wire.verb.strip_prefix("runner-") == Some(route)),
            "runner route does not match verb {}",
            wire.verb
        );
        self.exchange(&wire)
    }
}

fn upload_output(command: &mut Command, request: &RunnerRequest) -> Result<std::process::Output> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("Docker stdin was not piped")?;
    let bytes = serde_json::to_vec(request)?;
    let upload = wrq_runner::spawn_named("runner-upload", move || -> std::io::Result<()> {
        input.write_all(&bytes)?;
        input.write_all(b"\n")
    });
    let output = child.wait_with_output()?;
    let sent = upload
        .join()
        .map_err(|_panic| anyhow::anyhow!("runner upload panicked"))?;
    if output.status.success() {
        sent?;
    }
    Ok(output)
}

// Fence control messages are small. Regular files do not wait for a transport descendant to
// close its inherited descriptors, and reading a fixed prefix cannot chase a growing file.
fn fence_output(command: &mut Command, request: &RunnerRequest) -> Result<std::process::Output> {
    let mut input = tempfile::tempfile()?;
    serde_json::to_writer(&mut input, request)?;
    input.write_all(b"\n")?;
    input.rewind()?;
    let stdout = tempfile::tempfile()?;
    let stderr = tempfile::tempfile()?;
    let status = command
        .stdin(input)
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .status()?;
    Ok(std::process::Output {
        status,
        stdout: read_fence_output(stdout)?,
        stderr: read_fence_output(stderr)?,
    })
}

fn read_fence_output(file: std::fs::File) -> std::io::Result<Vec<u8>> {
    use std::os::unix::fs::FileExt;
    let size = u16::try_from(file.metadata()?.len()).unwrap_or(u16::MAX);
    let mut bytes = vec![0; usize::from(size)];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(bytes)
}

pub(crate) fn runner_result(verb: &str, mut reply: RunnerReply) -> Result<RunnerReply> {
    // The predecessor cannot accept a verb it does not implement.
    if verb == MODEL_START
        && reply.error.as_deref() == Some("unknown runner verb runner-model-start")
    {
        reply.error = None;
        reply.not_accepted = true;
    }
    if let Some(message) = reply.error {
        let message = if matches!(
            verb,
            "runner-adopt-unlabelled" | "runner-adopt-unlabelled-host"
        ) && message == format!("unknown runner verb {verb}")
        {
            "unsupported: runner does not support unlabelled image adoption".into()
        } else if verb == "runner-images-inventory"
            && message == "unknown runner verb runner-images-inventory"
        {
            "unsupported: runner does not support image inventory".into()
        } else if verb == "runner-images-plan"
            && message == "unknown runner verb runner-images-plan"
        {
            "unsupported: runner does not support image plan".into()
        } else {
            message
        };
        return Err(RunnerFault {
            message,
            safe_to_release: reply.safe_to_release,
            start_refused: reply.lent_create_settled,
            host: reply.host,
            instance: reply.instance,
            engine_stalled_secs: reply.engine_stalled_secs,
        }
        .into());
    }
    Ok(reply)
}
