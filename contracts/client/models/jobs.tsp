import "@typespec/http";
using TypeSpec.Http;
namespace Wrq;

model Source { project: string; worktree: string; agent: string | null; branch: string | null; repository?: string; /** Unauthenticated submitter label. */ owner?: string; }
model Probe { queue_percent: uint64; growth_percent: uint64 | null; expanding: boolean; }
model Eta { state: "eta"; eta_ms: uint64; confidence: string; }
model Withheld { state: "withheld"; reason: string; }
union Estimate { Eta, Withheld }
model TlaProgress { depth: uint64; generated: uint64; distinct: uint64; queue: uint64; estimate: Estimate; }
model CapFacts { running_s: uint64; cap_s: uint64; probe: Probe | null; progress: TlaProgress | null; estimate_note: string | null; }
model Pause { kind: string; text: string; tla?: CapFacts; }
model ForgejoViewSource {
  forge: string; forge_name?: string; project: string; commit: string | null; run: uint64 | null; ref: string | null; run_url: string | null; workflow_id?: string | null; actor?: string | null; event?: string | null;
}
model CpuSample { t: uint64; cpu: float64; }
model JobListRecord {
  /** The attempt ended; cleanup or final settlement is pending. */
  cleaning_up?: boolean;
  id: string; name: string; kind: string; state: string; hold: string | null; scratch_dir?: string | null;
  pause_requested: boolean; stopping_s: uint64 | null; pause: Pause | null; freeze_ready?: boolean;
  /** Paused job guidance: what happened, who acts, the next command, and what happens without action. */
  next_steps?: string[];
  outcome: string | null; written_bytes?: int64 | null; log_bytes?: uint64; priority: int32; source: Source; forgejo: ForgejoViewSource | null; host: string | null;
  cpus: uint32; platforms: string[] | null; cpu_ids: uint32[]; pool_size: uint32 | null; pool_lent?: boolean;
  @doc("Up to 60 samples of elapsed seconds and CPU cores used, oldest first; running jobs only.")
  @maxItems(60) cpu_series?: CpuSample[];
  cpu_reading_reason?: string;
  cpu_reading_partial?: boolean;
  mem_gib: float64; memory_note: string | null; cpu_rounding?: string; queued_s_ago: uint64; elapsed_s: uint64;
  cap_s: uint64 | null; enforced_cap_s?: uint64; position: uint64 | null; lines: uint64; live: boolean; container_count: uint64 | null;
  exit_code: int32 | null; expected: string | null; note: string | null;
  @format("date-time") submitted_at: string; @format("date-time") ended_at: string | null; archive_sha256?: string; source_tree_sha256?: string; spec?: string; size?: string;
  cache_id?: string; workers?: uint32; checkpoint_workers?: uint32 | null; log_error?: string; attempts?: AttemptEnd[];
}
// The bounded page omits platform and cache details; truncation is reported per row.
// With all=1 the response instead contains full legacy rows and no continuation header.
model PageJobRecord {
  ...OmitProperties<JobListRecord, "platforms" | "cache_id">;
  truncated?: boolean;
}
union PageJobsRow { JobListRecord, PageJobRecord }
model JobsResponse {
  @header("X-Wrq-Next-Before") next?: string;
  @header("X-Wrq-Snapshot-Age-Ms") snapshotAgeMs?: string;
  @body body: PageJobsRow[];
}

model RunFigures {
  cpu_mean: float64; cpu_median: float64; cpu_p90: float64; cpu_peak: float64; memory_peak: uint64;
  throttled_usec: uint64; frozen_usec: uint64; memory_summed?: boolean; contended_share?: float64 | null;
}
model AttemptFigures { attempt: uint64; figures: RunFigures | null; frozen_usec?: uint64; }
model AggregateFigures {
  cpu_mean: float64; cpu_median: float64; cpu_p90: float64; cpu_peak: float64;
  memory_mean: float64; memory_median: float64; memory_p90: float64; memory_peak: float64;
}
model LastFigures { cpu_p90_median: float64; memory_peak_max: uint64; }
model ResourceFigures {
  attempts: AttemptFigures[]; aggregate: AggregateFigures | null; coverage: "unknown" | "partial" | "complete";
  missing_attempts: uint64[]; partial_attempts: uint64[]; last_n: LastFigures | null; last_n_limit: uint64;
}
model JobStep {
  depth: uint32; name: string; state: string; started_s: uint64; duration_s: uint64 | null;
  @format("date-time") timestamp: string; line: uint64 | null;
}
model JobSample { t: uint64; cpu: float64; mem_gib: float64; containers: Record<ClientContainerMemory>; }
model UsageStep { elapsed_s: uint64; cpu: float64; attempts: uint64; }
model UsagePosition { elapsed_s: uint64; cpu_now: float64 | null; expected_mean: float64; expected_max: float64; }
// Wire rows are [job id, attempt number].
union UsageAttemptCell { string, uint64 }
model UsageProfile {
  steps: UsageStep[] | null; own_steps: UsageStep[] | null; attempts_used: uint64;
  coverage: "unknown" | "partial" | "complete"; reason: string | null; position: UsagePosition | null;
  missing_attempts: UsageAttemptCell[][]; partial_attempts: UsageAttemptCell[][];
}
model TlaDetailRun { id: string; configuration: string | null; spec_hash: string | null; config_hash: string | null; }
// Wire rows are [running_s, depth, generated, distinct, queue, size, memory_gib, disk_gib].
union JobLevelCell { uint64, float64 }
model TlaDetail {
  /** False if automatic symmetry is disabled for the TLA configuration; otherwise omitted. */
  autosymmetry?: boolean;
  running_s: uint64; cap_s: uint64; levels: (JobLevelCell | null)[][];
  run: TlaDetailRun; resumes: uint64[]; progress: TlaProgress | null; estimate_note: string | null; coarse: boolean;
  disk_gib: float64 | null; disk_cap_gib: float64 | null; probe: Probe | null;
}
model JobDetail {
  ...OmitProperties<JobListRecord, "attempts" | "cpu_series">;
  waiting_for?: string; build_waiting?: string; has_build_log?: boolean; attempt_number: uint64; attempts: AttemptEnd[]; @format("date-time") attempt_started_at: string | null;
  steps: JobStep[]; series: JobSample[]; last_output_s_ago: uint64 | null; peak_mem_gib: float64;
  /** Observed bytes written in the current or last attempt, by container name. Missing readings are omitted. */
  container_written_bytes?: Record<uint64>;
  declared_cpus: uint32; admitted_cpus: uint32 | null; service?: string; sidecars?: string[];
  lent_move: LentMove | null; lent_placement?: LentPlacement; overload_frozen_ms?: uint64; oom_reason: string | null; tla?: TlaDetail;
  usage_profile?: UsageProfile | null; usage_profile_unavailable?: string;
  resource_figures?: ResourceFigures | null; resource_figures_unavailable?: string;
}

model BuildLog { from: uint64; total: uint64; lines: string[]; }

model HistorySpread { mid: float64; half: float64; }
model HistoryEstimateEta {
  state: "eta"; runs: uint64; eta_ms: HistorySpread;
  peak_memory: HistorySpread | null; peak_disk: HistorySpread | null; coarse: boolean;
}
model HistoryEstimateWithheld {
  state: "withheld"; reason: "no_comparable_run" | "too_few_levels" | "no_elapsed_time";
}
model PreviousRunComparison { running_ms: uint64; difference_ms: int64; percent: float64; coarse: boolean; }
model RunComparison {
  depth: uint64; running_ms: uint64;
  previous: PreviousRunComparison | null;
  estimate: HistoryEstimateEta | HistoryEstimateWithheld;
}
model ComparisonAnswer { comparison: RunComparison | null; text: string | null; }

model PriorityRequestBody { priority: int32; }
model ResumeRequestBody { size?: string; timeout_secs?: uint64; memory_mib?: uint64; }
model JobControlResponse { id: string; phase: string; }
