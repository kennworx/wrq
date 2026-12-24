// AUTO-GENERATED directly from TypeSpec (contracts/client/main.tsp). Do not edit by hand.

export type Admission = { id: string; cpus: Array<number>; cpu_rounded_from?: number; borrowed: Array<number>; memory_mib: number; tools_max_bytes: number; tests_pool: PoolShare | null };
export type AdmitByHistory = { cpu: boolean; cpu_profile?: boolean; cpu_profile_horizon_secs?: number; memory: boolean; cpu_percentile: "median" | "p90" | "peak"; cpu_history_attempts: number; cpu_min_attempts: number; cpu_live_window_secs: number; contention_host_pct?: number; contention_container_pct?: number; contention_pool_load_pct?: number };
export type AdmitByLoad = { enabled: boolean; hold_pressure_pct: number; resume_pressure_pct: number; admit_below_load_pct?: number; target_load_pct?: number; contention_max_share?: number; settle_secs?: number; ramp_max_secs?: number };
export type AggregateFigures = { cpu_mean: number; cpu_median: number; cpu_p90: number; cpu_peak: number; memory_mean: number; memory_median: number; memory_p90: number; memory_peak: number };
export type AttemptEnd = { attempt: number; exit_code: number | null; signal: "None" | "Unknown" | { Named: string }; oom_killed: boolean; error: string | null; reason: "Exited" | "Cap" | "Paused" | "StoppedByWrq" | "Cancelled" | "Recovered"; ran_s: number; started_at?: number | null; ended_at?: number | null; waited_s?: number | null };
export type AttemptFigures = { attempt: number; figures: RunFigures | null; frozen_usec?: number };
export type BuildLog = { from: number; total: number; lines: Array<string> };
export type CapFacts = { running_s: number; cap_s: number; probe: Probe | null; progress: TlaProgress | null; estimate_note: string | null };
export type ClientAdmitted = { cpus: number; cpu_rounded_from?: number; cpu_rounding?: string; pool_size: number | null; pool_lent?: boolean; memory_mib: number; cap_secs: number | null; disk_cap_mib: number | null };
export type ClientAttempt = { overload_freeze?: FreezeTime; scratch_dir?: string | null; level_series: Array<ClientLevel>; level_sequence: number; facts: ClientExecFacts | null; host: string; started_ms: number; ended_ms: number | null; memory_limit: number; usage: ClientResourceUse; last_output_ms: number | null; steps: Array<ClientStep>; diagnostics: Array<string>; series: Array<ClientResourceSample>; frozen: boolean; pause_requested: boolean; oom_reason: string | null; log_lines: number | null };
export type ClientAttemptSummary = { scratch_dir?: string | null; last_output_ms: number | null; written_bytes?: number | null; started_ms?: number; ended_ms?: number | null };
export type ClientCancelAllRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "cancel-all"; manager_credential?: string; cancel_project?: string };
export type ClientCancelRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "cancel"; manager_credential?: string };
export type ClientCapabilities = { version: number; jobs: Array<string>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: TlaPolicy | null; runs: null; series: null; recovering: number | null; queue_hold: null; drain: null; switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null };
export type ClientCheckpoint = { attempt: string; recovery: ClientRecovery };
export type ClientComparison = { depth: number; running_ms: number; previous: ClientPrevious | null; estimate: ClientHistoryEta | ClientHistoryWithheld };
export type ClientContactDetails = { since_ms: number };
export type ClientContactLost = { LostContact: ClientContactDetails };
export type ClientContainerMemory = { anon_mib: number; file_mib: number; active_file_mib: number; current_mib: number; container_name?: string };
export type ClientDisk = { bytes: number; cap_bytes: number };
export type ClientExecFacts = { output_truncated: boolean; exit_status: number | null; signal: number | null; elapsed_ms: number; cap_exhausted: boolean; cap_reason: string | null; pause_kind: string | null; tla: ClientTlaFacts };
export type ClientExpectationFail = { Fail: string };
export type ClientForgejoSource = { forge: string; forge_name?: string; repo_id: number; run_id: number; project: string; commit: string | null; run: number | null; ref: string | null; run_url: string | null; title: string | null; workflow_id?: string | null; actor?: string | null; event?: string | null; resolved_repository: boolean };
export type ClientFreezeRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "freeze" };
export type ClientHistoryEta = { state: "eta"; runs: number; eta_ms: ClientSpread; peak_memory: ClientSpread | null; peak_disk: ClientSpread | null; coarse: boolean };
export type ClientHistoryWithheld = { state: "withheld"; reason: string };
export type ClientHoldRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "hold" };
export type ClientJob = { cleaning_up?: boolean; original_selection?: OriginalJobSelection; next_steps?: Array<string>; manager_note?: string; lent_move?: LentMove; lent_growth_pending?: Array<number>; lent_placement?: "pending" | "unknown" | "lent" | "tests"; attempts: Array<AttemptEnd>; admitted: ClientAdmitted | null; run: ClientRunTrack; prior_level_series: Array<ClientLevel>; meter: ClientMeter; prior_running_ms: number; checkpoint: ClientCheckpoint | null; checkpoint_bytes: number | null; resume: ClientResume | null; attempt_number: number; platforms: Array<string> | null; host: string | null; id: string; source: Source; forgejo: ClientForgejoSource | null; name: string; privileged_services: Array<string>; job_file: string; args: Array<string>; tree: string; archive_sha256?: string; source_tree_sha256?: string; phase: string; outcome: "Passed" | "Unexpected" | "Oom" | "Timeout" | "Cancelled" | RunFailed | RunError | RunPaused | null; written_bytes?: number | null; log_bytes?: number; main_service?: string; submitted_ms: number; cpu_ids: Array<number>; attempt: ClientAttempt | null; fault: string | null; tla: ClientTlaInput | null; expectation: "Pass" | ClientExpectationFail | null; references: Array<ClientReference>; priority: number | null; held: string | null; frozen: boolean; pause_requested: boolean; stopping_ms: number | null; ended_ms: number | null; size: string | null; ci: null; progress: ClientProgress | null; waiting?: Array<ClientWaiting>; waiting_truncated?: boolean; checkpoint_workers?: number; contact: "Running" | "HostLost" | ClientContactLost; grace_left_secs: number | null; host_state: string | null; lease_until: number };
export type ClientJobSummary = { cleaning_up?: boolean; original_selection?: OriginalJobSelection; id: string; name: string; source: Source; forgejo: ClientForgejoSource | null; archive_sha256?: string; source_tree_sha256?: string; phase: string; outcome: "Passed" | "Unexpected" | "Oom" | "Timeout" | "Cancelled" | RunFailed | RunError | RunPaused | null; written_bytes?: number | null; log_bytes?: number; submitted_ms: number; ended_ms: number | null; host: string | null; host_state: string | null; admitted: ClientAdmitted | null; privileged_services: Array<string>; attempt: ClientAttemptSummary | null; attempt_number?: number; attempts?: Array<AttemptEnd>; attempt_lines?: number; priority: number | null; size?: string; checkpoint_workers?: number; next_steps?: Array<string>; main_service?: string; image_build_warning?: string; manager_note?: string; held: string | null; frozen: boolean; pause_requested: boolean; progress: ClientProgress | null; waiting?: Array<ClientWaiting>; waiting_truncated?: boolean; contact: "Running" | "HostLost" | ClientContactLost; grace_left_secs: number | null };
export type ClientLeaseRenewal = { renewed: boolean };
export type ClientLevel = { kind: string; from_depth: number; to_depth: number; size: number; counts: RunCounts; level_baseline: RunCounts; counts_known: boolean; running_ms: number; resolution_ms: number; coarse: boolean; merged: boolean; resumes: number; wall_ms: number; resources: ClientLevelResources };
export type ClientLevelResources = { memory_current: number | null; memory_peak: number | null; engine_rss: number | null; engine_accounted: number | null; disk_bytes: number; disk_incomplete: boolean };
export type ClientLs = { recovery_checked?: number; snapshot_age_ms?: number; version: number; jobs: Array<ClientJobSummary>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: null; series: null; recovering: number | null; queue_hold: QueueHold | null; drain: null; switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null; forgejo_status?: string; next?: string; job_counts?: Record<string, number> };
export type ClientMemoryCap = { declared_mib: number; cap_mib: number; exclusive_cpu?: boolean; pool_alternative_mib?: number };
export type ClientMeter = { cpu_ms: number; mem_mib_ms: number; used_at_ms: number; noted_ms: number; waits: Array<ClientWait> };
export type ClientPauseRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "pause"; manager_credential?: string };
export type ClientPrevious = { running_ms: number; difference_ms: number; percent: number; coarse: boolean };
export type ClientPriorityRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "priority" };
export type ClientProgress = { position: number | null; waiting_for: string | null; tla: TlaProgress | null; comparison?: ClientComparison; history?: HistoryDisk; memory_cap?: ClientMemoryCap; workers?: ClientWorkers; disk?: ClientDisk };
export type ClientQueueHoldRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "queue-hold" };
export type ClientQueueReleaseRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "queue-release" };
export type ClientQueueStatus = { version: number; jobs: Array<string>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: null; series: null; recovering: number | null; queue_hold: QueueHold | null; drain: Drain | null; head_waiting?: string; head_memory_split?: MemorySplit; elastic_targets?: Array<ElasticGroupTarget>; switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null };
export type ClientRecovery = { cpus: number; fingerprint: number | null };
export type ClientReference = { source: Source; name: string; submitted_ms: number | null };
export type ClientReleaseRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "release" };
export type ClientReload = { version: number; jobs: Array<string>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: null; series: null; recovering: number | null; queue_hold: null; drain: null; switching_to: string | null; runner_version: null; runner_usage: null; runner_sha256: null };
export type ClientReloadRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "reload" };
export type ClientReplay = { next: ReplayCursor; text: string; stream: string | null; service: string | null; gap: boolean; ended: boolean; exit_code: number | null; phase?: "queued" | "running" | "ended"; more?: boolean; attempt?: number; attempt_changed?: boolean; wait_job?: ReplayJob };
export type ClientResourceSample = { timestamp_ms: number; cpu_millis: number; memory: number; containers?: Record<string, ClientContainerMemory> };
export type ClientResourceUse = { cpu_millis: number; peak_cpu_millis: number; cpu_reading_reason?: string; cpu_reading_partial?: boolean; memory: number; peak_memory: number; written_bytes?: number; container_written_bytes?: Record<string, number>; container_count: number | null; containers?: Record<string, ClientContainerMemory> };
export type ClientResume = { size: string | null; timeout_secs: number | null; memory_mib: number | null };
export type ClientResumeRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: ClientResume | null; verb: "resume"; manager_credential?: string };
export type ClientRuns = { version: number; jobs: Array<string>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: RunList | null; series: null; recovering: number | null; queue_hold: null; drain: null; switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null };
export type ClientRunSeries = { run: string; series: Array<ClientLevel> };
export type ClientRunTrack = { id: string; started_ms: number | null; paused_ms: number; spec_hash: string | null; config_hash: string | null };
export type ClientSeries = { version: number; jobs: Array<string>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: null; series: ClientRunSeries | null; recovering: number | null; queue_hold: null; drain: null; switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null };
export type ClientSpread = { mid: number; half: number };
export type ClientStatus = { recovery_checked?: number; image_reports?: Record<string, ImageReport>; version: number; jobs: Array<ClientJob>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: null; series: null; recovering: number | null; queue_hold: QueueHold | null; drain: null; switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null; forgejo_status?: string; next?: string; job_counts?: Record<string, number>; truncated?: boolean; omitted?: number };
export type ClientStep = { timestamp_ms: number; depth: number; name: string; status: string };
export type ClientTlaFacts = { probe: Probe | null; counts: RunCounts | null; errors: Array<string>; out_of_memory: boolean; checkpoint: string | null };
export type ClientTlaInput = { configuration: string; size: string | null; identity: string };
export type ClientUnfreezeRequest = { version: number; submission: null; id: string | null; worktree: string | null; after: number; lease: string | null; priority: number | null; reason: string | null; runs: null; resume: null; verb: "unfreeze" };
export type ClientVersion = { version: number; jobs: Array<string>; logs: Array<string>; cursor: number; progress: string; error: string | null; code: number; tla_policy: null; runs: null; series: null; recovering: number | null; queue_hold: null; drain: null; switching_to: null; runner_version: string | null; runner_usage: RunnerUsage | null; runner_sha256: string | null; runner_cpu?: ThreadCpuReport; http_route_costs?: Array<HttpRouteCost>; runner_usage_minute?: RunnerUsageMinute; runner_client_path?: string; handover?: boolean; runner_versions?: Array<RunnerVersion> | null; runner_pruning?: string | null; image_reports?: Record<string, ImageReport> };
export type ClientWait = { from_ms: number; to_ms: number; memory: boolean };
export type ClientWaiting = { host: string; numbers: WaitingNumbers | null; short: string; full: string; truncated?: boolean };
export type ClientWaitResult = { ended: boolean; exit_code: number | null; outcome: "Passed" | "Unexpected" | "Oom" | "Timeout" | "Cancelled" | RunFailed | RunError | RunPaused | null; original_selection?: OriginalJobSelection };
export type ClientWorkers = { workers: number; cpus: number };
export type ComparisonAnswer = { comparison: RunComparison | null; text: string | null };
export type ConfigHost = { host: string; platform: string; kinds: Array<string>; config: HostConfig };
export type ContactPolicy = { silent_after_secs: number; down_after_secs: number; lost_grace_secs: number };
export type Cpu = { id: number; job: string | null; borrowed: boolean };
export type CpuPressure = { avg10: number; avg60: number; load1_per_cpu: number };
export type CpuSample = { t: number; cpu: number };
export type CpuTime = { cpu_millis: number; minute_cpu_millis: number | null };
export type CpuTopologyEntry = { id: number; kind: string; core_id: number; siblings: Array<number> };
export type DiskPolicy = { min_free_mib: number; min_free_percent: number; device?: string; daily_write_warn?: number };
export type DiskSpace = { filesystem: string; free_bytes: number; total_bytes: number; floor_bytes: number; short: boolean };
export type DiskWrites = { device: string; written_today_bytes: number | null; written_24h_bytes: number | null; window_secs: number | null; approximate: boolean | null; warn_bytes: number; level?: "ok" | "warn"; text: string };
export type Drain = { jobs: Array<DrainJob>; idle_in_s: number };
export type DrainJob = { id: string; name: string; host: string; running_s: number; cap_s: number; left_s: number };
export type ElasticGroupTarget = { group: string; serving_hosts: number; draining_hosts: number; desired_hosts: number; min_hosts: number; max_hosts: number; unmet_jobs: number; host_hours_used_today: number; max_host_hours_per_day: number; spending_cap_reached: boolean; dry_run: boolean; reason: string };
export type Eta = { state: "eta"; eta_ms: number; confidence: string };
export type FleetHostVersion = { host: string; role: "coordinator" | "runner"; version: string | null; available: boolean };
export type ForgejoConfig = { cpu_values: Array<number>; memory_values_gib: Array<number>; default_cpus: number; default_memory_gib: number; api_url: string; scope: string; repositories: Array<string>; poll_interval_secs: number; token_file: string; freeze_ready?: Array<string>; freeze_cap_secs?: number; priority: number; ci_cap_secs: number; grace_secs: number; image: string; registration_file: string; config_dir: string; docker_socket: string; job_label: string | null; job_image: string; network: string | null; extra_hosts: Array<string>; ca_file: string | null; valid_volumes: Array<string> };
export type ForgejoViewSource = { forge: string; forge_name?: string; project: string; commit: string | null; run: number | null; ref: string | null; run_url: string | null; workflow_id?: string | null; actor?: string | null; event?: string | null };
export type FreezeTime = { since_ms: number | null; total_ms: number; last_unfreeze_ms?: number | null };
export type History = { total: number; jobs: Array<HistoryJob> };
export type HistoryDisk = { runs: number; series: number; used_bytes: number; cap_bytes: number };
export type HistoryEstimateEta = { state: "eta"; runs: number; eta_ms: HistorySpread; peak_memory: HistorySpread | null; peak_disk: HistorySpread | null; coarse: boolean };
export type HistoryEstimateWithheld = { state: "withheld"; reason: "no_comparable_run" | "too_few_levels" | "no_elapsed_time" };
export type HistoryJob = { cleaning_up?: boolean; id: string; name: string; kind: string; state: string; hold: string | null; scratch_dir?: string | null; pause_requested: boolean; stopping_s: number | null; pause: Pause | null; freeze_ready?: boolean; next_steps?: Array<string>; outcome: string | null; written_bytes?: number | null; log_bytes?: number; priority: number; source: Source; forgejo: ForgejoViewSource | null; host: string | null; cpus: number; platforms: Array<string> | null; cpu_ids: Array<number>; pool_size: number | null; pool_lent?: boolean; cpu_reading_reason?: string; cpu_reading_partial?: boolean; mem_gib: number; memory_note: string | null; cpu_rounding?: string; queued_s_ago: number; elapsed_s: number; cap_s: number | null; enforced_cap_s?: number; position: number | null; lines: number; live: boolean; container_count: number | null; exit_code: number | null; expected: string | null; note: string | null; submitted_ms: number; ended_ms: number | null; archive_sha256?: string; source_tree_sha256?: string; spec?: string; size?: string; cache_id?: string; workers?: number; checkpoint_workers?: number | null; log_error?: string; attempts?: Array<AttemptEnd>; peak_mem_gib: number };
export type HistoryPolicy = { keep_runs: number; max_disk_mib: number };
export type HistorySpread = { mid: number; half: number };
export type HoldRequestBody = { reason?: string };
export type Host = { forge_status?: Record<string, string>; image_report?: ImageReport; cpu_pressure?: CpuPressure | null; host: string; topology_source: string; topology: Array<HostTopologyCpu>; disk: Array<DiskSpace>; disk_writes?: DiskWrites; tests_pool: PoolView | null; lent_pool?: PoolView; state_volume?: StateVolumeSize; tla_cpus: Array<number>; general_cpus: Array<number>; cpus: Array<Cpu>; free_cpus: Array<number>; free_memory_mib: number; usable_memory_mib: number; log_reserve_mib?: number; state: string | null; running: Array<Admission>; frozen: Array<Admission>; waiting: Array<Waiting>; platform?: string; kinds?: Array<string>; available?: boolean; load?: number };
export type HostConfig = { recovery_parallelism?: number; allow_privileged: boolean; tla_cpus: Array<number>; general_cpus: Array<number>; topology?: Array<CpuTopologyEntry>; cpu_policy: string; cpu_mix: boolean; cpu_jobs: Record<string, string>; total_memory_mib: number; reserve_memory_mib: number; sizes: Sizes; tla: TlaPolicy; contact: ContactPolicy; history: HistoryPolicy; disk: DiskPolicy; tools: ToolsPolicy; storage?: StoragePolicy; metrics?: MetricRetention; image_keep_versions?: number; image_count_warn?: number; forgejo: ForgejoConfig | null; container_memory_cap_mib: number | null; exclusive_container_memory_cap_mib?: number; may_borrow_tla: boolean; borrow_tla_max_cpus: number; tests_pool: PoolConfig | null; admit_by_load?: AdmitByLoad; admit_by_history?: AdmitByHistory; lend_tla_as_pool?: boolean; lend_ci_as_pool?: boolean; freeze_on_overload?: boolean; overload_freeze?: OverloadThresholds };
export type HostTopologyCpu = { id: number; kind: string; core_id: number | null; siblings: Array<number> };
export type HttpRouteCost = { route: string; status_class: string; requests: number; cpu_us: number; response_bytes: number; p50_us: number; p99_us: number };
export type ImageReport = { count: number; wrq_count: number; total_bytes: number; count_warn: number; warn: boolean; sweep_ms: number; removed: number; kept: Record<string, number>; sweep_error?: string; dangling?: number; no_progress_passes?: number };
export type JobControlResponse = { id: string; phase: string };
export type JobDetail = { cleaning_up?: boolean; id: string; name: string; kind: string; state: string; hold: string | null; scratch_dir?: string | null; pause_requested: boolean; stopping_s: number | null; pause: Pause | null; freeze_ready?: boolean; next_steps?: Array<string>; outcome: string | null; written_bytes?: number | null; log_bytes?: number; priority: number; source: Source; forgejo: ForgejoViewSource | null; host: string | null; cpus: number; platforms: Array<string> | null; cpu_ids: Array<number>; pool_size: number | null; pool_lent?: boolean; cpu_reading_reason?: string; cpu_reading_partial?: boolean; mem_gib: number; memory_note: string | null; cpu_rounding?: string; queued_s_ago: number; elapsed_s: number; cap_s: number | null; enforced_cap_s?: number; position: number | null; lines: number; live: boolean; container_count: number | null; exit_code: number | null; expected: string | null; note: string | null; submitted_ms: number; ended_ms: number | null; archive_sha256?: string; source_tree_sha256?: string; spec?: string; size?: string; cache_id?: string; workers?: number; checkpoint_workers?: number | null; log_error?: string; waiting_for?: string; build_waiting?: string; has_build_log?: boolean; attempt_number: number; attempts: Array<AttemptEnd>; attempt_started_ms: number | null; steps: Array<JobStep>; series: Array<JobSample>; last_output_s_ago: number | null; peak_mem_gib: number; container_written_bytes?: Record<string, number>; declared_cpus: number; admitted_cpus: number | null; service?: string; sidecars?: Array<string>; lent_move: LentMove | null; lent_placement?: "pending" | "unknown" | "lent" | "tests"; overload_frozen_ms?: number; oom_reason: string | null; tla?: TlaDetail; usage_profile?: UsageProfile | null; usage_profile_unavailable?: string; resource_figures?: ResourceFigures | null; resource_figures_unavailable?: string };
export type JobListRecord = { cleaning_up?: boolean; id: string; name: string; kind: string; state: string; hold: string | null; scratch_dir?: string | null; pause_requested: boolean; stopping_s: number | null; pause: Pause | null; freeze_ready?: boolean; next_steps?: Array<string>; outcome: string | null; written_bytes?: number | null; log_bytes?: number; priority: number; source: Source; forgejo: ForgejoViewSource | null; host: string | null; cpus: number; platforms: Array<string> | null; cpu_ids: Array<number>; pool_size: number | null; pool_lent?: boolean; cpu_series?: Array<CpuSample>; cpu_reading_reason?: string; cpu_reading_partial?: boolean; mem_gib: number; memory_note: string | null; cpu_rounding?: string; queued_s_ago: number; elapsed_s: number; cap_s: number | null; enforced_cap_s?: number; position: number | null; lines: number; live: boolean; container_count: number | null; exit_code: number | null; expected: string | null; note: string | null; submitted_ms: number; ended_ms: number | null; archive_sha256?: string; source_tree_sha256?: string; spec?: string; size?: string; cache_id?: string; workers?: number; checkpoint_workers?: number | null; log_error?: string; attempts?: Array<AttemptEnd> };
export type JobSample = { t: number; cpu: number; mem_gib: number; containers: Record<string, ClientContainerMemory> };
export type JobStep = { depth: number; name: string; state: string; started_s: number; duration_s: number | null; timestamp_ms: number; line: number | null };
export type LastFigures = { cpu_p90_median: number; memory_peak_max: number };
export type LentMove = { at_ms: number; cpu_ids: Array<number> };
export type LogSearch = { q: string; matches: Array<number>; total_matches: number; scanned: number; ms: number };
export type LogWindow = { from: number; count: number; total: number; lines: Array<string>; streams: Array<string>; services: Array<string>; service_counts: Record<string, number>; sequences: Array<number>; newlines: Array<boolean>; ended: boolean; reset: boolean; stale_as_of?: number };
export type MemorySplit = { memory_mib: number; tmpfs_mib: number };
export type MetricRetention = { raw_days: number; rollup_days: number };
export type MultiConfig = { loaded_ms: number; volume_margin: number; history: HistoryDisk; hosts: Array<ConfigHost>; startup_fallback?: string | null };
export type OriginalJobSelection = { worktree: string; name: string; kind: "tla" | "quint" | "container"; configuration?: string; args?: Array<string>; size?: string; size_override?: string; engine?: string; timeout_secs?: number; priority?: number; autosymmetry?: boolean; tlc_opts?: Array<string>; module?: string; init?: string; step?: string; invariants?: Array<string>; temporal?: string; constraint?: string; must_fail?: string };
export type OverloadThresholds = { window_secs: number; live_percent: number; freeze_percent: number; unfreeze_percent: number };
export type PageJobRecord = { cleaning_up?: boolean; id: string; name: string; kind: string; state: string; hold: string | null; scratch_dir?: string | null; pause_requested: boolean; stopping_s: number | null; pause: Pause | null; freeze_ready?: boolean; next_steps?: Array<string>; outcome: string | null; written_bytes?: number | null; log_bytes?: number; priority: number; source: Source; forgejo: ForgejoViewSource | null; host: string | null; cpus: number; cpu_ids: Array<number>; pool_size: number | null; pool_lent?: boolean; cpu_series?: Array<CpuSample>; cpu_reading_reason?: string; cpu_reading_partial?: boolean; mem_gib: number; memory_note: string | null; cpu_rounding?: string; queued_s_ago: number; elapsed_s: number; cap_s: number | null; enforced_cap_s?: number; position: number | null; lines: number; live: boolean; container_count: number | null; exit_code: number | null; expected: string | null; note: string | null; submitted_ms: number; ended_ms: number | null; archive_sha256?: string; source_tree_sha256?: string; spec?: string; size?: string; workers?: number; checkpoint_workers?: number | null; log_error?: string; attempts?: Array<AttemptEnd>; truncated?: boolean };
export type Pause = { kind: string; text: string; tla?: CapFacts };
export type PeerQueueEntry = { entry_id: string; project: string; job_name: string; branch?: string; kind: string; platform: string; cpus: number; memory_mib: number; timeout_secs: number; wait_secs: number };
export type PeerQueueView = { peer_id: string; peer_name: string; stale: boolean; last_fresh_ms: number; entries: Array<PeerQueueEntry> };
export type PoolConfig = { cpus: Array<number> };
export type PoolJob = { id: string; cpus: number };
export type PoolLoad = { avg10: number; avg60: number; max_cpu_avg10: number };
export type PoolShare = { ids: Array<number>; cpus: number; lent?: boolean };
export type PoolView = { cpus: Array<number>; size: number; used: number; jobs: Array<PoolJob>; load: PoolLoad | null };
export type PreviousRunComparison = { running_ms: number; difference_ms: number; percent: number; coarse: boolean };
export type PriorityRequestBody = { priority: number };
export type Probe = { queue_percent: number; growth_percent: number | null; expanding: boolean };
export type Queue = { queue_hold: QueueHold | null; drain: Drain };
export type QueueHold = { since_ms: number; reason: string };
export type QueueHoldResponse = { queue_hold: QueueHold | null };
export type ReplayCursor = { seq: number; offset: number };
export type ReplayJob = { main_service: string | null; job: ClientJob };
export type ResourceFigures = { attempts: Array<AttemptFigures>; aggregate: AggregateFigures | null; coverage: "unknown" | "partial" | "complete"; missing_attempts: Array<number>; partial_attempts: Array<number>; last_n: LastFigures | null; last_n_limit: number };
export type RestartStatus = { state: "draining" | "restarting"; running_jobs: number; reason: string; target_version?: string };
export type ResumeRequestBody = { size?: string; timeout_secs?: number; memory_mib?: number };
export type RunComparison = { depth: number; running_ms: number; previous: PreviousRunComparison | null; estimate: HistoryEstimateEta | HistoryEstimateWithheld };
export type RunCounts = { depth: number; generated: number; distinct: number; queue: number };
export type RunError = { Error: string };
export type RunFailed = { Failed: number };
export type RunFigures = { cpu_mean: number; cpu_median: number; cpu_p90: number; cpu_peak: number; memory_peak: number; throttled_usec: number; frozen_usec: number; memory_summed?: boolean; contended_share?: number | null };
export type RunKey = { project: string; job: string; configuration: string };
export type RunList = { key: RunKey; reference: RunReference; runs: Array<RunView> };
export type RunnerPathCpu = { path: string; cpu_us: number };
export type RunnerThreadCpu = { thread: string; cpu_ms: number };
export type RunnerThreadMinute = { thread: string; cpu_ms: number; threads: number };
export type RunnerUsage = { rss_bytes: number; cpu_millis: number; running_ms: number };
export type RunnerUsageMinute = { ts_ms: number; build: string; process_cpu_ms: number; rss_mib: number | null; threads: number; open_connections: number | null; queue_waiting: number | null; queue_running: number | null; thread_groups: Array<RunnerThreadMinute>; paths: Array<HttpRouteCost> };
export type RunnerUsageWindow = { minutes: number; process_cpu_ms: number; exited_cpu_ms: number; thread_groups: Array<RunnerThreadCpu>; top_paths: Array<RunnerPathCpu> };
export type RunnerVersion = { version: string; protocol: number | null; ledger_schema: number | null; bad: string | null; skipped: string | null };
export type RunPaused = { Paused: StoredPause };
export type RunReference = { spec_hash: string | null; config_hash: string | null };
export type RunView = { run: string; key: RunKey; job_id: string; engine: string; identity: string; spec_hash: string | null; config_hash: string | null; size: string | null; host: string; source: Source; started_ms: number; ended_ms: number; outcome: "Passed" | "Unexpected" | "Oom" | "Timeout" | "Cancelled" | RunFailed | RunError | RunPaused; complete: boolean; running_ms: number; counts: RunCounts; peak_memory: number; peak_disk: number; paused_ms: number; comparable: boolean };
export type SingleConfig = { host: string; loaded_ms: number; history: HistoryDisk; config: HostConfig; startup_fallback?: string | null };
export type Sizes = { small: SizeSpec; medium: SizeSpec; big: SizeSpec };
export type SizeSpec = { cpus: number; memory_mib: number; time_cap_secs: number; may_borrow: boolean; disk_cap_mib: number | null };
export type Source = { project: string; worktree: string; agent: string | null; branch: string | null; repository?: string; owner?: string };
export type StateVolumeSize = { database_bytes: number; backups_bytes: number; attempts_bytes: number; archives_bytes: number; samples_bytes: number; partial: boolean; incomplete?: Record<string, string> };
export type Stats = { runner_usage?: StatsRunnerUsage; ci_by_forge?: Array<StatsForge>; window: string; runs: number; names: Array<StatsName>; overview: Array<StatsOverview>; sizes: Array<StatsSize>; totals: StatsTotals; choices: StatsChoices; metrics: StatsMetrics | null };
export type StatsAllocation = { host: string; scope: string; since_ms: number; used_cpu_millis: StatsGauge; used_memory: StatsGauge; declared_cpus: StatsGauge; declared_memory_mib: StatsGauge; ratio: StatsGauge | null; cpu_waiting: StatsGauge | null; memory_waiting: StatsGauge | null; reclaims: number; failed_reclaims?: number; freezes: number; frozen_usec: number; brake_held_ms?: number; brake_held_admissions?: number; overbooked_ms?: number; overbooked_admissions?: number };
export type StatsChoices = { projects: Array<string>; kinds: Array<string>; truncated: boolean };
export type StatsForge = { forge_name: string; runs: number; outcomes: Record<string, number> };
export type StatsGauge = { mean: number; max: number };
export type StatsHostTotal = { host: string | null; cpu_hours: number; memory_gib_hours: number; throttled_seconds: number | null };
export type StatsMetrics = { host_totals: Array<StatsHostTotal>; sampled_memory_gib_h: number | null; pool_totals?: Array<StatsPoolTotal>; samples_since_ms: number | null; allocations_since_ms: number | null; sample_hosts: Array<StatsSampleHost>; throttled_seconds: number | null; allocations: Array<StatsAllocation> };
export type StatsName = { kind: string; name: string; forge_name?: string; latest_job: string; runs: number; outcomes: Record<string, number>; declared_gib: number; peak_max_gib: number; peak_median_gib: number; peak_p95_gib: number; ratio: number | null; cpus: number; peak_cpus_max: number; running_s: StatsSpread; cap_s: number | null; wait_s: StatsSpread | null; waste_gib_h: number };
export type StatsOverview = { kind: string; project: string; name: string | null; latest_job: string; runs: number; outcomes: Record<string, number>; ratio: number | null; cpus: number; peak_cpus_max: number; running_s: StatsSpread; cap_s: number | null; wait_s: StatsSpread | null; waste_gib_h: number; declared_gib: number | null; peak_max_gib: number | null; peak_median_gib: number | null; peak_p95_gib: number | null };
export type StatsPoolTotal = { cpu_hours: number; memory_gib_hours: number; throttled_seconds: number | null; host: string; pool: string; since_ms: number };
export type StatsRunnerUsage = { hour: RunnerUsageWindow; day: RunnerUsageWindow };
export type StatsSampleHost = { host: string | null; since_ms: number };
export type StatsSize = { size: string; runs: number; outcomes: Record<string, number>; declared_gib: number; peak_max_gib: number; peak_median_gib: number; peak_p95_gib: number; ratio: number | null; cpus: number; peak_cpus_max: number; running_s: StatsSpread; cap_s: number | null; wait_s: StatsSpread | null; waste_gib_h: number };
export type StatsSpread = { median: number; p95: number; max: number };
export type StatsTotals = { runs: number; reserved_gib_h: number; used_gib_h: number; unused_share: number | null; reserved_cpu_h: number; used_cpu_h: number; idle_cpu_h: number; cpus: number; hours: number; memory_bound: number; cpu_bound: number };
export type Status = { recovering: number | null; queue_hold: QueueHold | null; version: string; usage: string | null; startup_fallback?: string | null; elastic_targets?: Array<ElasticGroupTarget>; peer_queues?: Array<PeerQueueView>; steal_placeholders?: Array<StealPlaceholderView> };
export type StealPlaceholderView = { placeholder_id: string; peer_id: string; peer_name: string; project: string; job_name: string; branch?: string; kind: string; host: string; cpus: number; memory_mib: number; stage: string };
export type StoragePolicy = { scratch_dir: string | null };
export type StoredPause = { kind: string; text: string };
export type ThreadCpu = { name: string; cpu_millis: number; minute_cpu_millis: number | null };
export type ThreadCpuReport = { process: CpuTime; threads: Array<ThreadCpu> };
export type TlaDetail = { autosymmetry?: boolean; running_s: number; cap_s: number; levels: Array<Array<number | null>>; run: TlaDetailRun; resumes: Array<number>; progress: TlaProgress | null; estimate_note: string | null; coarse: boolean; disk_gib: number | null; disk_cap_gib: number | null; probe: Probe | null };
export type TlaDetailRun = { id: string; configuration: string | null; spec_hash: string | null; config_hash: string | null };
export type TlaPolicy = { refuse_run: boolean; max_bytes: number; max_entries: number; history_factor: number; tlx_rev: string | null; jar_version: string | null };
export type TlaProgress = { depth: number; generated: number; distinct: number; queue: number; estimate: Eta | Withheld };
export type ToolsPolicy = { max_size_bytes: number };
export type UpdateProgress = { version: string; job_id: string; state: string; detail: string | null; elapsed_ms?: number; schema_changing?: boolean; has_job?: boolean };
export type UpdateRecord = { version: string; commit: string | null; trigger: string | null; job_id: string | null; build_started_ms: number | null; build_finished_ms: number | null; build_outcome: "Passed" | "Unexpected" | "Oom" | "Timeout" | "Cancelled" | RunFailed | RunError | RunPaused | null; build_failure: string | null; binary_sha256: string | null; ledger_schema: number | null; schema_changing: boolean | null; applied_ms: number | null; replaces: string | null; applied_outcome: string | { rolled_back: string }; ended_ms: number | null; apply_failure?: string };
export type UpdateReply = { message: string; version?: string };
export type UpdateRequest = { verb: "check" | "build" | "hold" | "unhold" | "apply" | "rollback" | "restart" | "cancel-restart"; commit?: string; allow_unverified?: boolean; version?: string; confirm_schema?: boolean; expected_commit?: string };
export type UpdateStatus = { current: string; check: string | null; held: boolean; builds: Array<UpdateProgress>; history: Array<UpdateRecord>; configured?: boolean; running_ms?: number; current_built_ms?: number; autoupdate?: boolean; autoupdate_status?: string; latest_failed_build?: UpdateProgress; hosts?: Array<FleetHostVersion>; restart?: RestartStatus };
export type UsagePosition = { elapsed_s: number; cpu_now: number | null; expected_mean: number; expected_max: number };
export type UsageProfile = { steps: Array<UsageStep> | null; own_steps: Array<UsageStep> | null; attempts_used: number; coverage: "unknown" | "partial" | "complete"; reason: string | null; position: UsagePosition | null; missing_attempts: Array<Array<string | number>>; partial_attempts: Array<Array<string | number>> };
export type UsageStep = { elapsed_s: number; cpu: number; attempts: number };
export type Waiting = { id: string; waiting_for: string | null; numbers: WaitingNumbers | null; why: string | null; short?: string; memory_split?: MemorySplit };
export type WaitingCountedCpus = { needs_milli_cpus: number; free_milli_cpus: number; pool_cpus: number; held_milli_cpus: number };
export type WaitingCountedMemory = { declared_mib: number; margin_mib: number };
export type WaitingEstimate = { result: WaitingStartNow | WaitingStartAvailable | WaitingStartUnavailable; interchangeable_cpus: boolean; ignores_lending: boolean; ignores_shares: boolean; first_position_only: boolean };
export type WaitingFirstEnd = { cap_secs: number; elapsed_secs: number; in_secs?: number };
export type WaitingNumbers = { needs_cpus: number; cpu_side: string; free_tla: number; total_tla: number; free_general: number; total_general: number; lent_tla: number; lending_cap: number; lent_holders: number; needs_memory_mib: number; free_memory_mib: number; total_memory_mib: number; cpu_holders: number; memory_holders: number; first_end: WaitingFirstEnd | null; position: number; total_waiting: number; higher_priority: number; hold: QueueHold | null; brake_reason?: string; load_reason?: string; pool_state?: string; pool_declared_cpus?: number; pool_overbooked_cpus?: number; settle_secs?: number; waits_for_cpus: boolean; waits_for_memory: boolean; pool_alternative_mib?: number; estimate?: WaitingEstimate; counted_cpus?: WaitingCountedCpus; counted_memory?: WaitingCountedMemory };
export type WaitingStartAvailable = { state: "available"; in_secs: number; source: string; typical_secs: number; samples: number; overdue_secs: number };
export type WaitingStartNow = { state: "now" };
export type WaitingStartUnavailable = { state: "unavailable"; reason: string };
export type Withheld = { state: "withheld"; reason: string };

export class ApiError extends Error {
  constructor(readonly status: number, message: string) {
    super(message);
  }
}

function buildQuery(params?: Record<string, string | number | boolean | Array<string | number | boolean> | null | undefined>): string {
  if (!params) return "";
  const sp = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (Array.isArray(v)) {
      for (const item of v) sp.append(k, String(item));
    } else if (v !== undefined && v !== null) {
      sp.set(k, String(v));
    }
  }
  const q = sp.toString();
  return q ? `?${q}` : "";
}

async function requestRaw(method: string, url: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
  const init: RequestInit = { method };
  if (signal !== undefined) init.signal = signal;
  if (body !== undefined) {
    init.headers = { "content-type": "application/json" };
    init.body = JSON.stringify(body);
  }
  const response = await fetch(url, init);
  if (!response.ok) {
    const text = await response.text().catch(() => "");
    let message = `${url}: ${response.status}`;
    try {
      const parsed = JSON.parse(text) as { error?: string };
      if (parsed.error) message = parsed.error;
    } catch { /* non-JSON error body keeps status message */ }
    throw new ApiError(response.status, message);
  }
  return response;
}

async function requestJson<T>(method: string, url: string, body?: unknown, signal?: AbortSignal): Promise<T> {
  const response = await requestRaw(method, url, body, signal);
  return (await response.json()) as T;
}

export const generatedApi = {
  clientCancel: (body: ClientCancelRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/cancel`, body, signal),
  clientCancelAll: (body: ClientCancelAllRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/cancel-all`, body, signal),
  clientCapabilities: (signal?: AbortSignal): Promise<ClientCapabilities> => requestJson<ClientCapabilities>("GET", `/api/v1/client/capabilities`, undefined, signal),
  clientCapabilitiesRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/capabilities`, undefined, signal),
  clientFreeze: (body: ClientFreezeRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/freeze`, body, signal),
  clientHold: (body: ClientHoldRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/hold`, body, signal),
  clientLease: (query?: { id: string; worktree?: string }, signal?: AbortSignal): Promise<ClientLeaseRenewal> => requestJson<ClientLeaseRenewal>("POST", `/api/v1/client/lease${buildQuery(query)}`, undefined, signal),
  clientLs: (query?: { worktree?: string; id?: string; limit?: number; before?: string }, signal?: AbortSignal): Promise<ClientLs> => requestJson<ClientLs>("GET", `/api/v1/client/ls${buildQuery(query)}`, undefined, signal),
  clientLsRaw: (query?: { worktree?: string; id?: string; limit?: number; before?: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/ls${buildQuery(query)}`, undefined, signal),
  clientPause: (body: ClientPauseRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/pause`, body, signal),
  clientPriority: (body: ClientPriorityRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/priority`, body, signal),
  clientQueueHold: (body: ClientQueueHoldRequest, signal?: AbortSignal): Promise<ClientQueueStatus> => requestJson<ClientQueueStatus>("POST", `/api/v1/client/queue-hold`, body, signal),
  clientQueueRelease: (body: ClientQueueReleaseRequest, signal?: AbortSignal): Promise<ClientQueueStatus> => requestJson<ClientQueueStatus>("POST", `/api/v1/client/queue-release`, body, signal),
  clientQueueStatus: (signal?: AbortSignal): Promise<ClientQueueStatus> => requestJson<ClientQueueStatus>("GET", `/api/v1/client/queue-status`, undefined, signal),
  clientQueueStatusRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/queue-status`, undefined, signal),
  clientRelease: (body: ClientReleaseRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/release`, body, signal),
  clientReload: (body: ClientReloadRequest, signal?: AbortSignal): Promise<ClientReload> => requestJson<ClientReload>("POST", `/api/v1/client/reload`, body, signal),
  clientReplay: (query?: { id: string; seq: number; offset: number; attempt?: number }, signal?: AbortSignal): Promise<ClientReplay> => requestJson<ClientReplay>("GET", `/api/v1/client/replay${buildQuery(query)}`, undefined, signal),
  clientReplayRaw: (query?: { id: string; seq: number; offset: number; attempt?: number }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/replay${buildQuery(query)}`, undefined, signal),
  clientResume: (body: ClientResumeRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/resume`, body, signal),
  clientRuns: (query?: { project: string; job: string; configuration: string; outcome?: string; complete?: boolean; engine?: string; spec_hash?: string; config_hash?: string; comparable?: boolean }, signal?: AbortSignal): Promise<ClientRuns> => requestJson<ClientRuns>("GET", `/api/v1/client/runs${buildQuery(query)}`, undefined, signal),
  clientRunsRaw: (query?: { project: string; job: string; configuration: string; outcome?: string; complete?: boolean; engine?: string; spec_hash?: string; config_hash?: string; comparable?: boolean }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/runs${buildQuery(query)}`, undefined, signal),
  clientSeries: (query?: { id: string }, signal?: AbortSignal): Promise<ClientSeries> => requestJson<ClientSeries>("GET", `/api/v1/client/series${buildQuery(query)}`, undefined, signal),
  clientSeriesRaw: (query?: { id: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/series${buildQuery(query)}`, undefined, signal),
  clientStatus: (query?: { worktree?: string; id?: string }, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("GET", `/api/v1/client/status${buildQuery(query)}`, undefined, signal),
  clientStatusRaw: (query?: { worktree?: string; id?: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/status${buildQuery(query)}`, undefined, signal),
  clientSubmit: (body: { archive: Record<string, unknown>; job_file: Record<string, unknown> }, query?: { id: string; project: string; worktree: string; agent?: string; branch?: string; repository?: string; owner?: string; name: string; args?: Array<string>; kind?: "tla" | "quint"; configuration?: string; size?: "small" | "medium" | "big"; identity?: string }, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/submit${buildQuery(query)}`, body, signal),
  clientSubmitFrom: (query?: { id: string; worktree: string; size: "small" | "medium" | "big" }, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/submit-from${buildQuery(query)}`, undefined, signal),
  clientUnfreeze: (body: ClientUnfreezeRequest, signal?: AbortSignal): Promise<ClientStatus> => requestJson<ClientStatus>("POST", `/api/v1/client/unfreeze`, body, signal),
  clientUpdateStatus: (signal?: AbortSignal): Promise<UpdateStatus> => requestJson<UpdateStatus>("GET", `/api/v1/client/update`, undefined, signal),
  clientUpdateStatusRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/update`, undefined, signal),
  clientUpdate: (body: UpdateRequest, signal?: AbortSignal): Promise<UpdateReply> => requestJson<UpdateReply>("POST", `/api/v1/client/update`, body, signal),
  clientUpdateProgress: (query?: { version: string }, signal?: AbortSignal): Promise<UpdateProgress> => requestJson<UpdateProgress>("GET", `/api/v1/client/update/progress${buildQuery(query)}`, undefined, signal),
  clientUpdateProgressRaw: (query?: { version: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/update/progress${buildQuery(query)}`, undefined, signal),
  clientVersion: (signal?: AbortSignal): Promise<ClientVersion> => requestJson<ClientVersion>("GET", `/api/v1/client/version`, undefined, signal),
  clientVersionRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/version`, undefined, signal),
  clientVersions: (signal?: AbortSignal): Promise<ClientVersion> => requestJson<ClientVersion>("GET", `/api/v1/client/versions`, undefined, signal),
  clientVersionsRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/versions`, undefined, signal),
  clientWait: (query?: { id: string }, signal?: AbortSignal): Promise<ClientWaitResult> => requestJson<ClientWaitResult>("GET", `/api/v1/client/wait${buildQuery(query)}`, undefined, signal),
  clientWaitRaw: (query?: { id: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/client/wait${buildQuery(query)}`, undefined, signal),
  config: (signal?: AbortSignal): Promise<SingleConfig | MultiConfig> => requestJson<SingleConfig | MultiConfig>("GET", `/api/v1/config`, undefined, signal),
  configRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/config`, undefined, signal),
  history: (query?: { project?: string; worktree?: string; kind?: string; outcome?: string; from?: number; to?: number; limit?: number; offset?: number }, signal?: AbortSignal): Promise<History> => requestJson<History>("GET", `/api/v1/history${buildQuery(query)}`, undefined, signal),
  historyRaw: (query?: { project?: string; worktree?: string; kind?: string; outcome?: string; from?: number; to?: number; limit?: number; offset?: number }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/history${buildQuery(query)}`, undefined, signal),
  historyRuns: (query?: { project: string; job: string; configuration: string; outcome?: string; complete?: boolean; engine?: string; spec?: string; config?: string; comparable?: boolean }, signal?: AbortSignal): Promise<RunList> => requestJson<RunList>("GET", `/api/v1/history/runs${buildQuery(query)}`, undefined, signal),
  historyRunsRaw: (query?: { project: string; job: string; configuration: string; outcome?: string; complete?: boolean; engine?: string; spec?: string; config?: string; comparable?: boolean }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/history/runs${buildQuery(query)}`, undefined, signal),
  historyRunSeries: (id: string, signal?: AbortSignal): Promise<ClientRunSeries> => requestJson<ClientRunSeries>("GET", `/api/v1/history/runs/${encodeURIComponent(String(id))}/series`, undefined, signal),
  historyRunSeriesRaw: (id: string, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/history/runs/${encodeURIComponent(String(id))}/series`, undefined, signal),
  hosts: (signal?: AbortSignal): Promise<Array<Host>> => requestJson<Array<Host>>("GET", `/api/v1/hosts`, undefined, signal),
  hostsRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/hosts`, undefined, signal),
  jobs: (query?: { project?: string; worktree?: string; kind?: string; outcome?: string; limit?: number; before?: string; all?: string }, signal?: AbortSignal): Promise<Array<JobListRecord | PageJobRecord>> => requestJson<Array<JobListRecord | PageJobRecord>>("GET", `/api/v1/jobs${buildQuery(query)}`, undefined, signal),
  jobsRaw: (query?: { project?: string; worktree?: string; kind?: string; outcome?: string; limit?: number; before?: string; all?: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs${buildQuery(query)}`, undefined, signal),
  jobDetail: (id: string, signal?: AbortSignal): Promise<JobDetail> => requestJson<JobDetail>("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}`, undefined, signal),
  jobDetailRaw: (id: string, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}`, undefined, signal),
  attemptLogWindow: (id: string, n: number, query?: { from?: number; count?: number; stream?: string; service?: string }, signal?: AbortSignal): Promise<LogWindow> => requestJson<LogWindow>("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/attempts/${encodeURIComponent(String(n))}/log${buildQuery(query)}`, undefined, signal),
  attemptLogWindowRaw: (id: string, n: number, query?: { from?: number; count?: number; stream?: string; service?: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/attempts/${encodeURIComponent(String(n))}/log${buildQuery(query)}`, undefined, signal),
  jobBuildLog: (id: string, query?: { from?: number }, signal?: AbortSignal): Promise<BuildLog> => requestJson<BuildLog>("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/build-log${buildQuery(query)}`, undefined, signal),
  jobBuildLogRaw: (id: string, query?: { from?: number }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/build-log${buildQuery(query)}`, undefined, signal),
  jobCancel: (id: string, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/cancel`, undefined, signal),
  jobComparison: (id: string, signal?: AbortSignal): Promise<ComparisonAnswer> => requestJson<ComparisonAnswer>("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/comparison`, undefined, signal),
  jobComparisonRaw: (id: string, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/comparison`, undefined, signal),
  jobFreeze: (id: string, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/freeze`, undefined, signal),
  jobHold: (id: string, body?: HoldRequestBody, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/hold`, body, signal),
  logWindow: (id: string, query?: { from?: number; count?: number; stream?: string; service?: string }, signal?: AbortSignal): Promise<LogWindow> => requestJson<LogWindow>("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/log${buildQuery(query)}`, undefined, signal),
  logWindowRaw: (id: string, query?: { from?: number; count?: number; stream?: string; service?: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/log${buildQuery(query)}`, undefined, signal),
  logSearch: (id: string, query?: { q?: string; limit?: number }, signal?: AbortSignal): Promise<LogSearch> => requestJson<LogSearch>("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/log/search${buildQuery(query)}`, undefined, signal),
  logSearchRaw: (id: string, query?: { q?: string; limit?: number }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/jobs/${encodeURIComponent(String(id))}/log/search${buildQuery(query)}`, undefined, signal),
  jobPause: (id: string, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/pause`, undefined, signal),
  jobPriority: (id: string, body: PriorityRequestBody, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("PATCH", `/api/v1/jobs/${encodeURIComponent(String(id))}/priority`, body, signal),
  jobRelease: (id: string, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/release`, undefined, signal),
  jobResume: (id: string, body?: ResumeRequestBody, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/resume`, body, signal),
  jobUnfreeze: (id: string, signal?: AbortSignal): Promise<JobControlResponse> => requestJson<JobControlResponse>("POST", `/api/v1/jobs/${encodeURIComponent(String(id))}/unfreeze`, undefined, signal),
  ledger: (signal?: AbortSignal): Promise<Array<Host>> => requestJson<Array<Host>>("GET", `/api/v1/ledger`, undefined, signal),
  ledgerRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/ledger`, undefined, signal),
  queue: (signal?: AbortSignal): Promise<Queue> => requestJson<Queue>("GET", `/api/v1/queue`, undefined, signal),
  queueRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/queue`, undefined, signal),
  queueHold: (body?: HoldRequestBody, signal?: AbortSignal): Promise<QueueHoldResponse> => requestJson<QueueHoldResponse>("POST", `/api/v1/queue/hold`, body, signal),
  queueRelease: (signal?: AbortSignal): Promise<QueueHoldResponse> => requestJson<QueueHoldResponse>("POST", `/api/v1/queue/release`, undefined, signal),
  stats: (query?: { project?: string; kind?: string; outcome?: string; window?: string }, signal?: AbortSignal): Promise<Stats> => requestJson<Stats>("GET", `/api/v1/stats${buildQuery(query)}`, undefined, signal),
  statsRaw: (query?: { project?: string; kind?: string; outcome?: string; window?: string }, signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/stats${buildQuery(query)}`, undefined, signal),
  status: (signal?: AbortSignal): Promise<Status> => requestJson<Status>("GET", `/api/v1/status`, undefined, signal),
  statusRaw: (signal?: AbortSignal): Promise<Response> => requestRaw("GET", `/api/v1/status`, undefined, signal),
};
