import "@typespec/http";
using TypeSpec.Http;
namespace Wrq;

// The exec version reply uses the common response envelope. Its jobs and logs are always empty.
model RunnerUsage { rss_bytes: uint64; cpu_millis: uint64; running_ms: uint64; }
model CpuTime { cpu_millis: uint64; minute_cpu_millis: uint64 | null; }
model ThreadCpu { name: string; ...CpuTime; }
model ThreadCpuReport { process: CpuTime; threads: ThreadCpu[]; }
model HttpRouteCost {
  route: string; status_class: string; requests: uint64; cpu_us: uint64; response_bytes: uint64;
  p50_us: uint64; p99_us: uint64;
}
model RunnerThreadCpu { thread: string; cpu_ms: uint64; }
model RunnerThreadMinute { ...RunnerThreadCpu; threads: uint64; }
model RunnerUsageMinute {
  @format("date-time") sampled_at: string; build: string; process_cpu_ms: uint64;
  rss_mib: uint64 | null; threads: uint64; open_connections: uint64 | null;
  queue_waiting: uint64 | null; queue_running: uint64 | null;
  thread_groups: RunnerThreadMinute[]; paths: HttpRouteCost[];
}
model RunnerVersion { version: string; protocol: uint32 | null; ledger_schema: uint32 | null; bad: string | null; skipped: string | null; }
model ImageReport {
  count: uint64; wrq_count: uint64; total_bytes: uint64; count_warn: uint64; warn: boolean;
  sweep_ms: uint64; removed: uint64; kept: Record<uint64>; sweep_error?: string;
  dangling?: uint64; no_progress_passes?: uint64;
}
model ClientVersion {
  version: uint32; jobs: string[]; logs: string[]; cursor: uint64; progress: string;
  error: string | null; code: uint8; tla_policy: null; runs: null; series: null;
  recovering: uint64 | null; queue_hold: null; drain: null; switching_to: null;
  runner_version: string | null; runner_usage: RunnerUsage | null; runner_sha256: string | null;
  runner_cpu?: ThreadCpuReport;
  http_route_costs?: HttpRouteCost[];
  runner_usage_minute?: RunnerUsageMinute;
  runner_client_path?: string;
  handover?: boolean;
  runner_versions?: RunnerVersion[] | null;
  runner_pruning?: string | null;
  image_reports?: Record<ImageReport>;
}

model UpdateProgress { version: string; job_id: string; state: string; detail: string | null; elapsed_ms?: uint64; schema_changing?: boolean; has_job?: boolean; }
model UpdateRecord { version: string; commit: string | null; trigger: string | null; job_id: string | null; build_started_ms: uint64 | null; build_finished_ms: uint64 | null; build_outcome: RunOutcome | null; build_failure: string | null; binary_sha256: string | null; ledger_schema: uint32 | null; schema_changing: boolean | null; applied_ms: uint64 | null; replaces: string | null; applied_outcome: string | { rolled_back: string }; ended_ms: uint64 | null; apply_failure?: string; }
model FleetHostVersion { host: string; role: "coordinator" | "runner"; version: string | null; available: boolean; }
model RestartStatus { state: "draining" | "restarting"; running_jobs: uint32; reason: string; target_version?: string; }
model UpdateStatus { current: string; check: string | null; held: boolean; builds: UpdateProgress[]; history: UpdateRecord[]; configured?: boolean; running_ms?: uint64; current_built_ms?: uint64; autoupdate?: boolean; autoupdate_status?: string; latest_failed_build?: UpdateProgress; hosts?: FleetHostVersion[]; restart?: RestartStatus; }
model UpdateRequest { verb: "check" | "build" | "hold" | "unhold" | "apply" | "rollback" | "restart" | "cancel-restart"; commit?: string; allow_unverified?: boolean; version?: string; confirm_schema?: boolean; expected_commit?: string; }
model UpdateReply { message: string; version?: string; }

model ClientCapabilities {
  version: uint32; jobs: string[]; logs: string[]; cursor: uint64; progress: string;
  error: string | null; code: uint8; tla_policy: TlaPolicy | null; runs: null; series: null;
  recovering: uint64 | null; queue_hold: null; drain: null; switching_to: null;
  runner_version: null; runner_usage: null; runner_sha256: null;
}

// Client responses preserve coordinator records, unlike the page's display records.
model ClientAdmitted { cpus: uint32; cpu_rounded_from?: uint32; cpu_rounding?: string; pool_size: uint32 | null; pool_lent?: boolean; memory_mib: uint64; cap_secs: uint64 | null; disk_cap_mib: uint64 | null; }
model ClientRunTrack { id: string; @format("date-time") started_at: string | null; paused: string; spec_hash: string | null; config_hash: string | null; }
model ClientWait { @format("date-time") from: string; @format("date-time") to: string; memory: boolean; }
model ClientMeter { cpu_ms: uint64; mem_mib_ms: uint64; @format("date-time") used_at: string; @format("date-time") noted_at: string; waits: ClientWait[]; }
model ClientRecovery { cpus: uint32; fingerprint: uint64 | null; }
model ClientCheckpoint { attempt: string; recovery: ClientRecovery; }
model ClientResume { size: string | null; timeout_secs: uint64 | null; memory_mib: uint64 | null; }
model ClientLevelResources { memory_current: uint64 | null; memory_peak: uint64 | null; engine_rss: uint64 | null; engine_accounted: uint64 | null; disk_bytes: uint64; disk_incomplete: boolean; }
model ClientLevel { kind: string; from_depth: uint64; to_depth: uint64; size: uint64; counts: RunCounts; level_baseline: RunCounts; counts_known: boolean; running_ms: uint64; resolution_ms: uint64; coarse: boolean; merged: boolean; resumes: uint64; wall_ms: uint64; resources: ClientLevelResources; }
model ClientTlaFacts { probe: Probe | null; counts: RunCounts | null; errors: string[]; out_of_memory: boolean; checkpoint: string | null; }
model ClientExecFacts { output_truncated: boolean; exit_status: int32 | null; signal: int32 | null; elapsed_ms: uint64; cap_exhausted: boolean; cap_reason: string | null; pause_kind: string | null; tla: ClientTlaFacts; }
model ClientContainerMemory { anon_mib: uint64; file_mib: uint64; active_file_mib: uint64; current_mib: uint64; container_name?: string; }
model ClientResourceUse { cpu_millis: uint64; peak_cpu_millis: uint64; cpu_reading_reason?: string; cpu_reading_partial?: boolean; memory: uint64; peak_memory: uint64; written_bytes?: uint64; container_written_bytes?: Record<uint64>; container_count: uint64 | null; containers?: Record<ClientContainerMemory>; }
model ClientResourceSample { timestamp_ms: uint64; cpu_millis: uint64; memory: uint64; containers?: Record<ClientContainerMemory>; }
model ClientStep { @format("date-time") timestamp: string; depth: uint32; name: string; status: string; }
model FreezeTime { @format("date-time") since: string | null; total: string; @format("date-time") last_unfreeze_at?: string | null; }
model ClientAttempt { overload_freeze?: FreezeTime; scratch_dir?: string | null; level_series: ClientLevel[]; level_sequence: uint64; facts: ClientExecFacts | null; host: string; @format("date-time") started_at: string; @format("date-time") ended_at: string | null; memory_limit: uint64; usage: ClientResourceUse; @format("date-time") last_output_at: string | null; steps: ClientStep[]; diagnostics: string[]; series: ClientResourceSample[]; frozen: boolean; pause_requested: boolean; oom_reason: string | null; log_lines: uint64 | null; }
model ClientTlaInput { configuration: string; size: string | null; identity: string; }
union ClientExpectationName { "Pass" }
model ClientExpectationFail { Fail: string; }
union ClientExpectation { ClientExpectationName, ClientExpectationFail }
model ClientReference { source: Source; name: string; @format("date-time") submitted_at: string | null; }
union ClientContactName { "Running", "HostLost" }
model ClientContactDetails { @format("date-time") since: string; }
model ClientContactLost { LostContact: ClientContactDetails; }
union ClientContact { ClientContactName, ClientContactLost }
model ClientSpread { mid: uint64; half: uint64; }
model ClientHistoryEta { state: "eta"; runs: uint64; eta_ms: ClientSpread; peak_memory: ClientSpread | null; peak_disk: ClientSpread | null; coarse: boolean; }
model ClientHistoryWithheld { state: "withheld"; reason: string; }
union ClientHistoryEstimate { ClientHistoryEta, ClientHistoryWithheld }
model ClientPrevious { running_ms: uint64; difference_ms: int64; percent: int64; coarse: boolean; }
model ClientComparison { depth: uint64; running_ms: uint64; previous: ClientPrevious | null; estimate: ClientHistoryEstimate; }
model ClientMemoryCap { declared_mib: uint64; cap_mib: uint64; exclusive_cpu?: boolean; pool_alternative_mib?: uint64; }
model ClientWorkers { workers: uint32; cpus: uint32; }
model ClientDisk { bytes: uint64; cap_bytes: uint64; }
model ClientProgress { position: uint64 | null; waiting_for: string | null; tla: TlaProgress | null; comparison?: ClientComparison; history?: HistoryDisk; memory_cap?: ClientMemoryCap; workers?: ClientWorkers; disk?: ClientDisk; }
model ClientForgejoSource { forge: string; forge_name?: string; repo_id: uint64; run_id: uint64; project: string; commit: string | null; run: uint64 | null; ref: string | null; run_url: string | null; title: string | null; workflow_id?: string | null; actor?: string | null; event?: string | null; resolved_repository: boolean; }
model ClientWaiting { host: string; numbers: WaitingNumbers | null; short: string; full: string; truncated?: boolean; }
union AttemptSignal { "None", "Unknown", { Named: string } }
union AttemptEndReason { "Exited", "Cap", "Paused", "StoppedByWrq", "Cancelled", "Recovered" }
model AttemptEnd { attempt: uint32; exit_code: int64 | null; signal: AttemptSignal; oom_killed: boolean; error: string | null; reason: AttemptEndReason; ran_s: uint64; @format("date-time") started_at?: string | null; @format("date-time") ended_at?: string | null; waited_s?: uint64 | null; }
union LentPlacement { "pending", "unknown", "lent", "tests" }
model LentMove { at_ms: uint64; cpu_ids: uint32[]; }
/** Non-secret selection from the saved declaration, independent of scoped display aliases. */
model OriginalJobSelection {
  worktree: string;
  name: string;
  kind: "tla" | "quint" | "container";
  configuration?: string;
  args?: string[];
  size?: string;
  size_override?: string;
  engine?: string;
  timeout_secs?: uint64;
  priority?: uint32;
  autosymmetry?: boolean;
  tlc_opts?: string[];
  module?: string;
  `init`?: string;
  step?: string;
  invariants?: string[];
  temporal?: string;
  constraint?: string;
  must_fail?: string;
}
model ClientJob {
  /** The attempt ended; cleanup or final settlement is pending. */
  cleaning_up?: boolean;
  original_selection?: OriginalJobSelection;
  next_steps?: string[];
  manager_note?: string;
  lent_move?: LentMove; lent_growth_pending?: uint32[]; lent_placement?: LentPlacement;
  attempts: AttemptEnd[];
  admitted: ClientAdmitted | null; run: ClientRunTrack; prior_level_series: ClientLevel[]; meter: ClientMeter;
  prior_running_ms: uint64; checkpoint: ClientCheckpoint | null; checkpoint_bytes: uint64 | null; resume: ClientResume | null;
  attempt_number: uint64; platforms: string[] | null; host: string | null; id: string; source: Source; forgejo: ClientForgejoSource | null; name: string;
  privileged_services: string[]; job_file: string; args: string[]; tree: string; archive_sha256?: string; source_tree_sha256?: string; phase: string; outcome: RunOutcome | null; written_bytes?: int64 | null; log_bytes?: uint64;
  /** Present for a single-job listing; empty when the job has no sidecars. */
  main_service?: string;
  @format("date-time") submitted_at: string; cpu_ids: uint32[]; attempt: ClientAttempt | null; fault: string | null; tla: ClientTlaInput | null;
  expectation: ClientExpectation | null; references: ClientReference[]; priority: int32 | null; held: string | null;
  frozen: boolean; pause_requested: boolean; @format("date-time") stopping_at: string | null; @format("date-time") ended_at: string | null; size: string | null;
  ci: null; progress: ClientProgress | null; waiting?: ClientWaiting[]; waiting_truncated?: boolean; checkpoint_workers?: uint32; contact: ClientContact;
  grace_left_secs: uint64 | null; host_state: string | null; @format("date-time") lease_until: string;
}
model ClientStatus {
  recovery_checked?: uint64;
  image_reports?: Record<ImageReport>;
  version: uint32; jobs: ClientJob[]; logs: string[]; cursor: uint64; progress: string; error: string | null; code: uint8;
  tla_policy: null; runs: null; series: null; recovering: uint64 | null; queue_hold: QueueHold | null; drain: null;
  switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null; forgejo_status?: string; next?: string; job_counts?: Record<uint64>; truncated?: boolean; omitted?: uint64;
}

// Listing retains the fields rendered by the CLI and the last-output time used by JSON clients.
model ClientAttemptSummary { scratch_dir?: string | null; @format("date-time") last_output_at: string | null; written_bytes?: uint64 | null; @format("date-time") started_at?: string; @format("date-time") ended_at?: string | null; }
model ClientJobSummary {
  /** The attempt ended; cleanup or final settlement is pending. */
  cleaning_up?: boolean;
  original_selection?: OriginalJobSelection;
  id: string; name: string; source: Source; forgejo: ClientForgejoSource | null;
  archive_sha256?: string; source_tree_sha256?: string;
  phase: string; outcome: RunOutcome | null; written_bytes?: int64 | null; log_bytes?: uint64; @format("date-time") submitted_at: string; @format("date-time") ended_at: string | null;
  host: string | null; host_state: string | null; admitted: ClientAdmitted | null;
  privileged_services: string[]; attempt: ClientAttemptSummary | null; attempt_number?: uint64; attempts?: AttemptEnd[]; attempt_lines?: uint64; priority: int32 | null;
  /** Resolved model size for the paused job's resume command. */
  size?: string;
  /** CPU count fixed by a TLC checkpoint; resume without an explicit size. */
  checkpoint_workers?: uint32;
  /** Paused job guidance computed from the full job. */
  next_steps?: string[];
  /** Always sent for an id lookup: the main service when sidecars exist, otherwise an empty string. Absent on older coordinators. */
  main_service?: string;
  image_build_warning?: string;
  manager_note?: string;
  held: string | null; frozen: boolean; pause_requested: boolean; progress: ClientProgress | null; waiting?: ClientWaiting[]; waiting_truncated?: boolean;
  contact: ClientContact; grace_left_secs: uint64 | null;
}
model ClientLs {
  recovery_checked?: uint64;
  snapshot_age_ms?: uint64;
  version: uint32; jobs: ClientJobSummary[]; logs: string[]; cursor: uint64; progress: string; error: string | null; code: uint8;
  tla_policy: null; runs: null; series: null; recovering: uint64 | null; queue_hold: QueueHold | null; drain: null;
  switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null; forgejo_status?: string; next?: string; job_counts?: Record<uint64>;
}

// The exec request envelope as sent for job controls.
model ClientControlFields {
  version: uint32; submission: null; id: string | null;
  worktree: string | null; after: uint64; lease: string | null; priority: int32 | null;
  reason: string | null; runs: null;
}
model ClientCancelRequest { ...ClientControlFields; resume: null; verb: "cancel"; manager_credential?: string; }
model ClientCancelAllRequest { ...ClientControlFields; resume: null; verb: "cancel-all"; manager_credential?: string; cancel_project?: string; }
model ClientPriorityRequest { ...ClientControlFields; resume: null; verb: "priority"; }
model ClientPauseRequest { ...ClientControlFields; resume: null; verb: "pause"; manager_credential?: string; }
model ClientFreezeRequest { ...ClientControlFields; resume: null; verb: "freeze"; }
model ClientUnfreezeRequest { ...ClientControlFields; resume: null; verb: "unfreeze"; }
model ClientHoldRequest { ...ClientControlFields; resume: null; verb: "hold"; }
model ClientReleaseRequest { ...ClientControlFields; resume: null; verb: "release"; }
model ClientResumeRequest { ...ClientControlFields; resume: ClientResume | null; verb: "resume"; manager_credential?: string; }
model ClientQueueHoldRequest { ...ClientControlFields; resume: null; verb: "queue-hold"; }
model ClientQueueReleaseRequest { ...ClientControlFields; resume: null; verb: "queue-release"; }
model ClientReloadRequest { ...ClientControlFields; resume: null; verb: "reload"; }
model ClientReload {
  version: uint32; jobs: string[]; logs: string[]; cursor: uint64; progress: string; error: string | null; code: uint8;
  tla_policy: null; runs: null; series: null; recovering: uint64 | null; queue_hold: null; drain: null;
  switching_to: string | null; runner_version: null; runner_usage: null; runner_sha256: null;
}

enum RunOutcomeName { Passed, Unexpected, Oom, Timeout, Cancelled }
model RunFailed { Failed: int32; }
model RunError { Error: string; }
model StoredPause { kind: string; text: string; }
model RunPaused { Paused: StoredPause; }
union RunOutcome { RunOutcomeName, RunFailed, RunError, RunPaused }
model RunCounts { depth: uint64; generated: uint64; distinct: uint64; queue: uint64; }
model RunView {
  run: string; key: RunKey; job_id: string; engine: string; identity: string;
  spec_hash: string | null; config_hash: string | null; size: string | null;
  host: string; source: Source; @format("date-time") started_at: string; @format("date-time") ended_at: string; outcome: RunOutcome;
  complete: boolean; running: string; counts: RunCounts; peak_memory: uint64;
  peak_disk: uint64; paused: string; comparable: boolean;
}
model RunList { key: RunKey; reference: RunReference; runs: RunView[]; }
model ClientRuns {
  version: uint32; jobs: string[]; logs: string[]; cursor: uint64; progress: string;
  error: string | null; code: uint8; tla_policy: null; runs: RunList | null; series: null;
  recovering: uint64 | null; queue_hold: null; drain: null; switching_to: null;
  runner_version: null; runner_usage: null; runner_sha256: null;
}
model ClientRunSeries { run: string; series: ClientLevel[]; }
model ClientSeries {
  version: uint32; jobs: string[]; logs: string[]; cursor: uint64; progress: string;
  error: string | null; code: uint8; tla_policy: null; runs: null; series: ClientRunSeries | null;
  recovering: uint64 | null; queue_hold: null; drain: null; switching_to: null;
  runner_version: null; runner_usage: null; runner_sha256: null;
}
model ErrorBody { error: string; }
@error model BadRequest { @statusCode statusCode: 400; @body body: ErrorBody; }

/** Public job, outcome wording inputs and main service; progress contains only the memory cap. Omitted above 64 KiB or when unavailable. */
model ReplayJob { main_service: string | null; job: ClientJob; }
model ClientReplay {
  next: ReplayCursor; text: string; stream: string | null; service: string | null;
  gap: boolean; ended: boolean; exit_code: int32 | null;
  /** Current job phase: queued, running or ended. */
  phase?: "queued" | "running" | "ended";
  /** Output remains after this chunk. */
  more?: boolean;
  /** One-based attempt containing this output; absent on older coordinators. */
  attempt?: uint64;
  /** The requested cursor belonged to another attempt and was reset. */
  attempt_changed?: boolean;
  /** Present at the first chunk or the final chunk of an ended job when available. */
  wait_job?: ReplayJob;
}
model ClientWaitResult { ended: boolean; exit_code: int32 | null; outcome: RunOutcome | null; original_selection?: OriginalJobSelection; }
model ClientLeaseRenewal { renewed: boolean; }
