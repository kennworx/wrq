import { generatedApi, type ElasticGroupTarget, type PeerQueueView, type StealPlaceholderView, type UpdateRequest } from "./generated/apiClient";
export type { ElasticGroupTarget, PeerQueueView, StealPlaceholderView };

/** Publication order is meaningful only within the same coordinator process. */
export type SnapshotOrder = { epoch: string; seq: number };

export type Job = {
  /** The publication of this page, from the response header. */
  snapshot?: SnapshotOrder | undefined;
  freeze_ready?: boolean;
  id: string;
  name: string;
  kind: "container" | "tla" | "quint";
  cleaning_up?: boolean;
  state: "running" | "queued" | "stopping" | "paused" | "ended" | "frozen" | "held";
  ended_ms?: number | null;
  outcome: string | null;
  priority: number;
  source: { project: string; worktree: string; /** The git branch (or short commit) of the worktree; absent on a job recorded before it was kept. */ branch?: string | null; /** Unauthenticated submitter label. */ owner?: string };
  /** Resolved Forgejo CI source, absent for other jobs or older coordinators. */
  forgejo?: { forge: string; forge_name?: string; project: string; commit: string | null; run: number | null; ref: string | null; run_url: string | null; workflow_id?: string | null; actor?: string | null; event?: string | null } | null;
  host: string;
  cpus: number;
  /** The CPU ids the job is pinned to; empty until it is admitted. */
  cpu_ids: number[];
  /** The size of the pool the job was admitted into, in CPUs. Null for a job pinned to ids. */
  pool_size?: number | null;
  pool_lent?: boolean;
  mem_gib: number;
  /** Live attempt writes while running, final job writes when ended; absent when unknown. */
  written_bytes?: number | null;
  log_bytes?: number;
  /** Containers attributed at the last usage sample; null or absent when unknown. */
  container_count?: number | null;
  /** In words, when the host's container memory cap lowered the job's memory: "declared 22 GiB, capped to 8 GiB". */
  memory_note?: string | null;
  /** The server's explanation when whole cores increased the CPU grant. */
  cpu_rounding?: string | null;
  /** Running list only: up to 60 points in elapsed seconds and CPU cores, newest last. */
  cpu_series?: { t: number; cpu: number }[];
  queued_s_ago: number;
  elapsed_s: number;
  cpu_reading_reason?: string;
  cpu_reading_partial?: boolean;
  /** Size class cap and, when different, the enforced attempt cap in seconds. */
  cap_s?: number | null;
  enforced_cap_s?: number;
  position: number | null;
  build_waiting?: string | null;
  has_build_log?: boolean;
  lines: number;
  live: boolean;
  note: string | null;
  /** Why a held job waits (empty if no reason was given); null for any other job. */
  hold: string | null;
  pause_requested: boolean;
  /** Whole seconds the job has been stopping (being cancelled or stopped); null when it is not. */
  stopping_s?: number | null;
  /** Why a paused job is paused, and for a cap stop its facts; null for any other job (absent from an older coordinator: read it as requested). */
  pause?: Pause | null;
  /** What happened, who acts, the next commands, and what happens without action, as reported by the CLI. */
  next_steps?: string[];
  /** A TLA or Quint job's size and the module it checks. */
  size?: string;
  spec?: string;
  /** A TLA or Quint job's engine threads, against `cpus`: tlx runs one per CPU, TLC as many as wrote its checkpoint. */
  workers?: number;
  /** The workers a TLC checkpoint fixes for a resume, whatever the size; null for tlx or without a checkpoint. */
  checkpoint_workers?: number | null;
  /** The service that runs a container job's command, and its sidecars (a job's detail only). */
  service?: string;
  sidecars?: string[];
};

/**
 * What a paused job waits for: `requested` (the owner paused it), `cap` (it reached its size's running-time cap: a decision),
 * `interrupted` (a runner stop or host restart) or `resume_failed`. `text` names the cap or checkpoint; `tla` is the list's
 * view of a cap stop (the cap it stopped at, the running time it used, the probe and the estimate).
 */
export type Pause = {
  kind: "requested" | "cap" | "interrupted" | "resume_failed";
  text: string;
  tla?: { running_s: number; cap_s: number; probe: TlaDetail["probe"]; progress: TlaProgress | null; estimate_note: string | null };
};

/** The hold of the whole queue: since when (Unix ms) and the reason the operator gave (empty if none). */
export type QueueHold = { since_ms: number; reason: string };

/** A running job against its time cap, in seconds: what a restart waits for. */
export type DrainJob = { id: string; name: string; host: string; running_s: number; cap_s: number; left_s: number };
/** The running jobs, the one with the most time left first, and the most time any has left: the hosts are idle within it. */
export type Drain = { jobs: DrainJob[]; idle_in_s: number };

export type Step = { depth: number; name: string; state: string; started_s: number; duration_s: number | null; line: number | null };
export type ContainerMemory = { anon_mib: number; file_mib: number; active_file_mib: number; current_mib: number; container_name?: string };
export type Sample = { t: number; cpu: number; mem_gib: number; containers?: Record<string, ContainerMemory> };
/** A TLA or Quint check's standing, as the coordinator's `TlaProgress` serialises it. */
export type TlaProgress = {
  depth: number;
  generated: number;
  distinct: number;
  queue: number;
  estimate: { state: "eta"; eta_ms: number; confidence: "firm" | "coarse" } | { state: "withheld"; reason: string };
};
/** What the job page's progress panel draws; `levels` rows are `[running_s, depth, generated, distinct, queue]`. */
export type TlaDetail = {
  /** Running time across resumes: what the cap applies to, not this attempt's elapsed time. */
  running_s: number;
  /**
   * `[running_s, depth, generated, distinct, queue, size, memory_gib, disk_gib]`: `size` is the new distinct states of
   * the level, the memory is null before a sample; the last three are absent from an older coordinator.
   */
  levels: [number, number, number, number, number, number?, (number | null)?, number?][];
  /** False when automatic symmetry is disabled for the selected TLA configuration. */
  autosymmetry?: boolean;
  /** The run's id, configuration and hashes: what keys its comparison with earlier runs (absent from an older coordinator). */
  run?: { id: string; configuration: string | null; spec_hash: string | null; config_hash: string | null };
  /** The running seconds at which each resume happened (absent from an older coordinator). */
  resumes?: number[];
  progress: TlaProgress | null;
  estimate_note: string | null;
  coarse: boolean;
  cap_s: number;
  /** The engine's data on disk against the disk cap of the job's size, in GiB; null without a cap or before the first sample (absent from an older coordinator). */
  disk_gib?: number | null;
  disk_cap_gib?: number | null;
  probe: { queue_percent: number; growth_percent: number | null; expanding: boolean } | null;
};
/** A mean with the distance to the farthest run that made it. */
export type HistorySpread = { mid: number; half: number };
/** The estimate from earlier runs of the same configuration, or why there is none (#88). */
export type HistoryEstimate =
  | { state: "eta"; runs: number; eta_ms: HistorySpread; peak_memory: HistorySpread | null; peak_disk: HistorySpread | null; coarse: boolean }
  | { state: "withheld"; reason: "no_comparable_run" | "too_few_levels" | "no_elapsed_time" };
/** A running TLA job at its level against the newest comparable complete run, and the estimate from up to five such runs. */
export type RunComparison = {
  depth: number;
  running_ms: number;
  previous: { running_ms: number; difference_ms: number; percent: number; coarse: boolean } | null;
  estimate: HistoryEstimate;
};
/** `text` is the line `wrq status` shows for it. */
export type ComparisonAnswer = { comparison: RunComparison | null; text: string | null };
/** One run of a configuration in the run history; times in Unix ms, memory and disk in bytes. */
export type RunEntry = {
  run: string;
  outcome: string | Record<string, unknown>;
  complete: boolean;
  /** Its spec and configuration hashes equal the reference's. */
  comparable: boolean;
  running_ms: number;
  ended_ms: number;
  engine: string;
  peak_memory: number;
  peak_disk: number;
};
export type RunList = { runs: RunEntry[] };
/** A level record of a stored series. */
export type RunRecord = {
  kind: string;
  from_depth: number;
  to_depth: number;
  size: number;
  counts_known: boolean;
  running_ms: number;
  coarse: boolean;
  resources: { memory_current: number | null; memory_peak: number | null; disk_bytes: number };
};
export type AttemptEnd = { attempt: number; ran_s: number; started_at: number | null; ended_at: number | null; waited_s: number | null };
export type RunFigures = { cpu_mean: number; cpu_median: number; cpu_p90: number; cpu_peak: number; memory_peak: number; throttled_usec: number; frozen_usec: number; contended_share?: number | null };
export type ResourceFigures = {
  attempts: { attempt: number; figures: RunFigures | null; frozen_usec?: number }[];
  aggregate: { cpu_mean: number; cpu_median: number; cpu_p90: number; cpu_peak: number; memory_mean: number; memory_median: number; memory_p90: number; memory_peak: number } | null;
  coverage: "complete" | "partial" | "unknown";
  missing_attempts: number[]; partial_attempts: number[];
  last_n: { cpu_p90_median: number; memory_peak_max: number } | null; last_n_limit: number;
};
export type UsageStep = { elapsed_s: number; cpu: number; attempts: number };
export type UsageProfile = {
  steps: UsageStep[] | null; attempts_used: number; coverage: "complete" | "partial" | "unknown";
  missing_attempts: [string, number][]; partial_attempts: [string, number][]; reason: string | null;
  position: { elapsed_s: number; cpu_now: number | null; expected_mean: number; expected_max: number } | null;
  own_steps: UsageStep[] | null;
};
export type JobDetail = Job & { container_written_bytes?: Record<string, number>; waiting_for?: string; overload_frozen_ms?: number; lent_placement?: "pending" | "unknown" | "lent" | "tests"; lent_move?: { at_ms: number; cpu_ids: number[] } | null; declared_cpus?: number; admitted_cpus?: number | null; usage_profile?: UsageProfile | null; usage_profile_unavailable?: string; resource_figures?: ResourceFigures; resource_figures_unavailable?: string; attempt_number: number; attempts: AttemptEnd[]; attempt_started_ms: number | null; steps: Step[]; series: Sample[]; last_output_s_ago: number | null; peak_mem_gib: number; /** Why a job ended out of memory when its containers together passed the quota: names the quota and container readings. */ oom_reason?: string | null; tla?: TlaDetail };

/** `services` names each line's service, and `service_counts` counts the lines per service (both absent from an older coordinator). */
export type LogPage = { from: number; count: number; total: number; lines: string[]; streams: string[]; services?: string[]; service_counts?: Record<string, number>; sequences: number[]; reset: boolean; ended: boolean; stale_as_of?: number };
export type LogSearch = { q: string; matches: number[]; total_matches: number; scanned: number; ms: number };
/** One server-sent batch of the live tail. */
export type TailBatch = LogPage;
/** Logical bytes by kind; a partial scan counts only files visited. */
export type StateVolumeSize = { database_bytes: number; backups_bytes: number; attempts_bytes: number; archives_bytes: number; samples_bytes: number; partial: boolean; incomplete?: Record<string, "partial" | "unknown"> };
/** A filesystem of the host's runner: free against the floor under which the host admits no new job. Absent from an older coordinator. */
export type Disk = { filesystem: string; free_bytes: number; total_bytes: number; floor_bytes: number; short: boolean };
/** The host's tests pool: its CPUs, how many of them the running jobs hold (their declared CPUs added up) and those jobs. */
type PoolLoad = { avg10: number; avg60: number; max_cpu_avg10: number };
export type TestsPool = { cpus: number[]; size: number; used: number; jobs: { id: string; cpus: number }[]; load: PoolLoad | null };
export type ImageReport = { count: number; wrq_count: number; total_bytes: number; count_warn: number; warn: boolean; sweep_ms: number; removed: number; kept: Record<string, number>; sweep_error?: string; dangling?: number; no_progress_passes?: number };
export type Host = { host: string; state?: string | null; available?: boolean; snapshot?: SnapshotOrder | undefined; forge_status?: Record<string, string>; image_report?: ImageReport; cpu_pressure?: { avg10: number; avg60: number; load1_per_cpu: number } | null; disk_writes?: { device: string; written_today_bytes?: number | null; written_24h_bytes?: number | null; window_secs?: number | null; approximate?: boolean | null; warn_bytes?: number; level?: "ok" | "warn" | null; text: string }; topology_source?: string; topology?: { id: number; kind: string; core_id: number | null; siblings: number[] }[]; disk?: Disk[]; state_volume?: StateVolumeSize; /** Older servers can omit the tests pool. */ tests_pool?: TestsPool | null; lent_pool?: TestsPool | null; tla_cpus: number[]; general_cpus: number[]; free_memory_mib: number; log_reserve_mib?: number; cpus: { id: number; job: string | null; borrowed: boolean }[]; waiting: { id: string; waiting_for: string | null; why?: string | null; short?: string | null }[] };
/**
 * An ended job. `exit_code` is the code of a failed job (null otherwise); `expected` says what a check that passed was
 * expected to find (`Safety is violated`), null when it expected a clean pass.
 */
export type HistoryJob = Job & { ended_ms: number | null; peak_mem_gib: number; exit_code?: number | null; expected?: string | null };
/** One page of the history, newest first; `total` counts every job the filters match, not only this page's. */
export type HistoryPage = { total: number; jobs: HistoryJob[] };
/** A median, 95th percentile and largest value. */
export type Spread = { median: number; p95: number; max: number };
/** The columns of a name's row and of a size's row in `/api/v1/stats`; memory in GiB, times in seconds. */
export type StatsNumbers = {
  runs: number;
  /** Runs per outcome: `passed`, `failed`, `paused` (the owner's or the system's), `at_cap` (stopped at the size's time cap), `oom`, ... (an outcome with no run is absent). */
  outcomes: Record<string, number>;
  declared_gib: number;
  peak_max_gib: number;
  peak_median_gib: number;
  peak_p95_gib: number;
  /** Declared over the largest peak; null when no run used any memory. */
  ratio: number | null;
  cpus: number;
  peak_cpus_max: number;
  running_s: Spread;
  /** The size's time cap; null for a container job. */
  cap_s: number | null;
  /** Submitted to started; null when no run has a wait of its own. */
  wait_s: Spread | null;
  /** Declared minus the largest peak, GiB held for the median running hour. */
  waste_gib_h: number;
};
export type StatsName = StatsNumbers & { kind: string; name: string; forge_name?: string; /** The job of this name that ended last. */ latest_job: string };
type StatsMemory = "declared_gib" | "peak_max_gib" | "peak_median_gib" | "peak_p95_gib";
export type StatsOverview =
  | (StatsNumbers & { kind: "container"; project: string; name: string; latest_job: string })
  | (Omit<StatsNumbers, StatsMemory> & Record<StatsMemory, null> & { kind: "tla" | "quint"; project: string; name: null; latest_job: string });
export type StatsSize = StatsNumbers & { size: string };
/** What the host held against what its jobs used over the window; hours are of the window, shares are 0 to 1. */
export type StatsTotals = {
  /** Runs counted: those whose use was metered. */
  runs: number;
  reserved_gib_h: number;
  used_gib_h: number;
  /** The share of the reserved memory never used; null when nothing was reserved. */
  unused_share: number | null;
  reserved_cpu_h: number;
  used_cpu_h: number;
  idle_cpu_h: number;
  cpus: number;
  hours: number;
  /** The shares of the hours in which a job waited for memory, and for CPUs. */
  memory_bound: number;
  cpu_bound: number;
};
export type StatsGauge = { mean: number; max: number };
export type StatsAllocation = {
  host: string; scope: string; since_ms: number;
  used_cpu_millis: StatsGauge | null; used_memory: StatsGauge | null;
  declared_cpus: StatsGauge | null; declared_memory_mib: StatsGauge | null;
  ratio: StatsGauge | null; cpu_waiting: StatsGauge | null; memory_waiting: StatsGauge | null;
  reclaims: number; failed_reclaims?: number; freezes: number; frozen_usec: number;
  brake_held_ms?: number; brake_held_admissions?: number;
  overbooked_ms?: number; overbooked_admissions?: number;
};
type StatsSampleTotal = { cpu_hours: number; memory_gib_hours: number; throttled_seconds: number | null };
export type StatsMetrics = { samples_since_ms: number | null; sample_hosts: { host: string | null; since_ms: number }[]; allocations_since_ms: number | null; throttled_seconds: number | null; sampled_memory_gib_h: number | null; host_totals: (StatsSampleTotal & { host: string | null })[]; pool_totals?: (StatsSampleTotal & { host: string; pool: string; since_ms: number })[]; allocations: StatsAllocation[] };
export type RunnerUsageWindow = {
  minutes: number; process_cpu_ms: number; exited_cpu_ms: number;
  thread_groups: { thread: string; cpu_ms: number }[];
  top_paths: { path: string; cpu_us: number }[];
};
export type Stats = { runner_usage?: { hour: RunnerUsageWindow; day: RunnerUsageWindow }; ci_by_forge?: { forge_name: string; runs: number; outcomes: Record<string, number> }[]; window: string; runs: number; names: StatsName[]; overview: StatsOverview[]; sizes: StatsSize[]; totals: StatsTotals; metrics?: StatsMetrics | null; choices?: { projects: string[]; kinds: string[]; truncated: boolean } };
export type HostConfig = { host: string; loaded_ms: number; config: Record<string, unknown> };

async function getResponse(path: string, signal?: AbortSignal): Promise<Response> {
  const response = await fetch(path, { signal });
  if (!response.ok) throw new Error(`${path}: ${response.status}`);
  return response;
}

async function get<T>(path: string, signal?: AbortSignal): Promise<T> {
  return (await getResponse(path, signal)).json() as Promise<T>;
}

async function snapshotRows<T extends { snapshot?: SnapshotOrder | undefined }>(response: Response): Promise<T[]> {
  const stamp = /^([0-9a-f]{32}):(\d+)$/.exec(response.headers.get("X-Wrq-Snapshot") ?? "");
  const rows = await response.json() as T[];
  const seq = Number(stamp?.[2]);
  return stamp && Number.isSafeInteger(seq)
    ? rows.map((row) => ({ ...row, snapshot: { epoch: stamp[1]!, seq } }))
    : rows;
}

/** The first ended row is newest in the bounded poll; its identity changes when another job ends. */
export function newestEnded(jobs: Job[] | undefined): string {
  const job = jobs?.find((item) => item.state === "ended");
  return job ? `${job.id}:${job.ended_ms ?? ""}` : "";
}

/** A control verb of the coordinator, the same operations `wrq` sends. */
export type Verb = "cancel" | "pause" | "resume" | "freeze" | "unfreeze" | "hold" | "release";
/** The overrides of a resume; a field left out keeps the job's own. */
export type ResumeBody = { size?: "small" | "medium" | "big"; timeout_secs?: number; memory_mib?: number };

export type UpdateBuild = { version: string; job_id: string; state: string; detail: string | null; elapsed_ms?: number; schema_changing?: boolean; has_job?: boolean };
export type UpdateRecord = {
  version: string; commit: string | null; trigger: string | null; job_id: string | null;
  build_started_ms: number | null; build_finished_ms: number | null; build_failure: string | null;
  schema_changing: boolean | null; applied_ms: number | null; ended_ms: number | null;
  replaces: string | null; applied_outcome: string | { rolled_back: string }; apply_failure?: string;
};
export type FleetHostVersion = { host: string; role: "coordinator" | "runner"; version: string | null; available: boolean };
export type RestartStatus = { state: "draining" | "restarting"; running_jobs: number; reason: string; target_version?: string };
export type UpdateStatus = { current: string; check: string | null; held: boolean; configured?: boolean; running_ms?: number; current_built_ms?: number; builds: UpdateBuild[]; history: UpdateRecord[]; autoupdate?: boolean; autoupdate_status?: string; latest_failed_build?: UpdateBuild; hosts?: FleetHostVersion[]; restart?: RestartStatus };
export type UpdateCommand = { verb: "check" | "hold" | "unhold" | "restart" | "cancel-restart" } | { verb: "build"; expected_commit: string } | { verb: "apply"; version: string; confirm_schema?: boolean };

async function jobsPage(before?: string) {
  const r = await generatedApi.jobsRaw({ limit: 200, before });
  const rawAge = r.headers.get("X-Wrq-Snapshot-Age-Ms");
  const age = rawAge === null ? NaN : Number(rawAge);
  return {
    jobs: await snapshotRows<Job>(r),
    next: r.headers.get("X-Wrq-Next-Before"),
    snapshotAgeMs: Number.isSafeInteger(age) && age >= 0 ? age : undefined,
  };
}

export const api = {
  jobs: async (): Promise<{ jobs: Job[]; snapshotAgeMs?: number }> => {
    const jobs: Job[] = [];
    let next: string | null = null;
    let snapshotAgeMs: number | undefined;
    do {
      const page = await jobsPage(next ?? undefined);
      jobs.push(...page.jobs);
      if (page.snapshotAgeMs !== undefined) {
        snapshotAgeMs = Math.max(snapshotAgeMs ?? 0, page.snapshotAgeMs);
      }
      next = page.next;
    } while (next && jobs.filter((job) => job.state === "ended").length < 100);
    let ended = 0;
    return { jobs: jobs.filter((job) => job.state !== "ended" || ++ended <= 100), snapshotAgeMs };
  },
  /**
   * `recovering` is the number of running jobs the start is still checking against Docker; null once it is done.
   * `queue_hold` is the hold of the whole queue, null when there is none (absent from an older coordinator).
   * `version` is the one the runner runs (absent from a runner that predates it).
   * `usage` is the line that says what the runner process uses of its own (absent where it cannot be read).
   */
  status: () => generatedApi.status() as Promise<{ recovering: number | null; queue_hold?: QueueHold | null; version?: string; usage?: string | null; startup_fallback?: string | null; elastic_targets?: ElasticGroupTarget[]; peer_queues?: PeerQueueView[]; steal_placeholders?: StealPlaceholderView[] }>,
  /** The hold of the whole queue, and what a restart waits for. */
  queue: () => generatedApi.queue() as Promise<{ queue_hold: QueueHold | null; drain: Drain }>,
  hosts: async () => snapshotRows<Host>(await generatedApi.hostsRaw()),
  config: () => generatedApi.config() as Promise<HostConfig>,
  updates: () => generatedApi.clientUpdateStatus() as Promise<UpdateStatus>,
  updateProgress: (version: string) => generatedApi.clientUpdateProgress({ version }) as Promise<UpdateBuild>,
  update: (body: UpdateCommand) => generatedApi.clientUpdate(body as UpdateRequest) as Promise<{ error?: string; message: string; version?: string }>,
  history: (query: string) => get<HistoryPage>(`/api/v1/history?${query}`),
  /** A running TLA job against its earlier runs (`comparison` is null for any other job). */
  comparison: (id: string) => generatedApi.jobComparison(id) as Promise<ComparisonAnswer>,
  /** The runs of one configuration, newest first, each flagged comparable with the given hashes. */
  runs: (query: string) => get<RunList>(`/api/v1/history/runs?${query}`),
  /** One run's level series; a 404 when retention dropped it. */
  runSeries: (run: string) => generatedApi.historyRunSeries(run) as Promise<{ run: string; series: RunRecord[] }>,
  stats: (query: string) => get<Stats>(`/api/v1/stats?${query}`),
  job: (id: string) => generatedApi.jobDetail(id) as Promise<JobDetail>,
  buildLog: (id: string, from: number | null, signal: AbortSignal) => generatedApi.jobBuildLog(id, from == null ? undefined : { from }, signal),
  log: (id: string, from: number, count: number, stream: string, signal?: AbortSignal) => get<LogPage>(`/api/v1/jobs/${id}/log?from=${from}&count=${count}${stream}`, signal),
  attemptLog: async (id: string, attempt: number, from: number, count: number, stream: string, signal?: AbortSignal) => {
    const response = await fetch(`/api/v1/jobs/${id}/attempts/${attempt}/log?from=${from}&count=${count}${stream}`, { signal });
    if (!response.ok) {
      const body = await response.json().catch(() => ({})) as { error?: string; retention_age_s?: number };
      if (response.status === 410) throw new Error(`${body.error ?? "Log expired"}. ${body.retention_age_s == null ? "Retention policy unknown." : `Retention age: ${body.retention_age_s} seconds.`}`);
      throw new Error(body.error ?? `Log unavailable (${response.status}).`);
    }
    return response.json() as Promise<LogPage>;
  },
  search: (id: string, q: string) => generatedApi.logSearch(id, { q, limit: 1000 }) as Promise<LogSearch>,
  raw: (id: string) => `/api/v1/jobs/${id}/log/raw`,
  control: async (id: string, verb: Verb, body?: ResumeBody | { reason: string }) => {
    switch (verb) {
      case "cancel": await generatedApi.jobCancel(id); return;
      case "pause": await generatedApi.jobPause(id); return;
      case "resume": await generatedApi.jobResume(id, body as ResumeBody | undefined); return;
      case "freeze": await generatedApi.jobFreeze(id); return;
      case "unfreeze": await generatedApi.jobUnfreeze(id); return;
      case "hold": await generatedApi.jobHold(id, body as { reason?: string } | undefined); return;
      case "release": await generatedApi.jobRelease(id); return;
    }
  },
  /** Hold the whole queue: no job starts on any host until it is released; nothing running is touched. */
  holdQueue: async (reason: string) => { await generatedApi.queueHold({ reason }); },
  releaseQueue: async () => { await generatedApi.queueRelease(); },
  priority: async (id: string, priority: number) => { await generatedApi.jobPriority(id, { priority }); },
  tail: (id: string, from: number, stream: string, after?: number) => `/api/v1/jobs/${id}/tail?from=${from}${stream}${after == null ? "" : `&after=${after}`}`,
  authStatus: async (): Promise<AuthSession> => {
    try {
      const response = await fetch("/auth/me");
      if (response.status === 401) {
        const provResp = await fetch("/auth/providers").catch(() => null);
        const provData = provResp?.ok ? (await provResp.json() as { providers?: string[] }) : {};
        return { enabled: true, authenticated: false, providers: provData.providers ?? [] };
      }
      if (!response.ok) return { enabled: false, authenticated: true };
      return response.json() as Promise<AuthSession>;
    } catch {
      return { enabled: false, authenticated: true };
    }
  },
  authLogout: async () => {
    await fetch("/auth/logout", { method: "POST" });
  },
};

export type AuthSession = {
  enabled: boolean;
  authenticated: boolean;
  sub?: string;
  email?: string | null;
  provider?: string;
  providers?: string[];
};
