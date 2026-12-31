import "@typespec/http";
using TypeSpec.Http;
namespace Wrq;

model QueueHold {
  @format("date-time") since: string;
  reason: string;
}

model ElasticGroupTarget {
  group: string;
  serving_hosts: uint32;
  draining_hosts: uint32;
  desired_hosts: uint32;
  min_hosts: uint32;
  max_hosts: uint32;
  unmet_jobs: uint32;
  host_hours_used_today: float64;
  max_host_hours_per_day: uint32;
  spending_cap_reached: boolean;
  dry_run: boolean;
  reason: string;
}

model PeerQueueEntry {
  entry_id: string;
  project: string;
  job_name: string;
  branch?: string;
  kind: string;
  platform: string;
  cpus: uint32;
  memory_mib: uint64;
  timeout_secs: uint64;
  wait_secs: uint64;
}

model PeerQueueView {
  peer_id: string;
  peer_name: string;
  stale: boolean;
  last_fresh_ms: uint64;
  entries: PeerQueueEntry[];
}

model StealPlaceholderView {
  placeholder_id: string;
  peer_id: string;
  peer_name: string;
  project: string;
  job_name: string;
  branch?: string;
  kind: string;
  host: string;
  cpus: uint32;
  memory_mib: uint64;
  stage: string;
}

model Status {
  recovering: uint64 | null;
  queue_hold: QueueHold | null;
  version: string;
  usage: string | null;
  startup_fallback?: string | null;
  elastic_targets?: ElasticGroupTarget[];
  peer_queues?: PeerQueueView[];
  steal_placeholders?: StealPlaceholderView[];
}

model DiskSpace {
  filesystem: string; free_bytes: uint64; total_bytes: uint64; floor_bytes: uint64; short: boolean;
}
@doc("Logical file bytes by kind in one host's state volume. Partial scans cover only the files visited.")
model StateVolumeSize {
  database_bytes: uint64;
  backups_bytes: uint64;
  attempts_bytes: uint64;
  archives_bytes: uint64;
  samples_bytes: uint64;
  partial: boolean;
  @doc("Kinds that did not finish: partial means a subtotal is present; unknown means there is no subtotal and the byte field is only a placeholder.")
  incomplete?: Record<string>;
}

model DiskWrites {
  device: string; written_today_bytes: uint64 | null; written_24h_bytes: uint64 | null;
  window: string | null; approximate: boolean | null; warn_bytes: uint64;
  level?: "ok" | "warn"; text: string;
}
model Cpu { id: uint32; job: string | null; borrowed: boolean; }
model HostTopologyCpu { id: uint32; kind: string; core_id: uint32 | null; siblings: uint32[]; }
model PoolJob { id: string; cpus: uint32; }
model PoolLoad { avg10: float64; avg60: float64; max_cpu_avg10: float64; }
@doc("The server also writes the deprecated constant `mode: \"limit\"` for older clients. Current clients ignore this compatibility field.")
model PoolView { cpus: uint32[]; size: uint64; used: uint32; jobs: PoolJob[]; load: PoolLoad | null; }
@doc("The server also writes the deprecated constant `mode: \"limit\"` for older clients. Current clients ignore this compatibility field.")
model PoolShare { ids: uint32[]; cpus: uint32; lent?: boolean; }
model Admission { id: string; cpus: uint32[]; cpu_rounded_from?: uint32; borrowed: uint32[]; memory_mib: uint64; tools_max_bytes: uint64; tests_pool: PoolShare | null; }
model WaitingFirstEnd { cap_secs: uint64; elapsed_secs: uint64; in_secs?: uint64; }
model WaitingStartNow { state: "now"; }
model WaitingStartAvailable { state: "available"; in_secs: uint64; source: string; typical_secs: uint64; samples: uint64; overdue_secs: uint64; }
model WaitingStartUnavailable { state: "unavailable"; reason: string; }
union WaitingStartResult { WaitingStartNow, WaitingStartAvailable, WaitingStartUnavailable }
model WaitingEstimate { result: WaitingStartResult; interchangeable_cpus: boolean; ignores_lending: boolean; ignores_shares: boolean; first_position_only: boolean; }
model WaitingCountedCpus { needs_milli_cpus: uint64; free_milli_cpus: uint64; pool_cpus: uint64; held_milli_cpus: uint64; }
model WaitingCountedMemory { declared_mib: uint64; margin_mib: uint64; }
model WaitingNumbers {
  needs_cpus: uint32; cpu_side: string; free_tla: uint64; total_tla: uint64;
  free_general: uint64; total_general: uint64; lent_tla: uint64; lending_cap: uint64; lent_holders: uint64;
  needs_memory_mib: uint64; free_memory_mib: uint64; total_memory_mib: uint64;
  cpu_holders: uint64; memory_holders: uint64; first_end: WaitingFirstEnd | null;
  position: uint64; total_waiting: uint64; higher_priority: uint64; hold: QueueHold | null;
  brake_reason?: string; load_reason?: string; pool_state?: string;
  pool_declared_cpus?: uint32; pool_overbooked_cpus?: uint32; settle_secs?: uint64;
  waits_for_cpus: boolean; waits_for_memory: boolean; pool_alternative_mib?: uint64; estimate?: WaitingEstimate; counted_cpus?: WaitingCountedCpus; counted_memory?: WaitingCountedMemory;
}
model MemorySplit { memory_mib: uint64; tmpfs_mib: uint64; }
model Waiting { id: string; waiting_for: string | null; numbers: WaitingNumbers | null; why: string | null; short?: string; memory_split?: MemorySplit; }
model CpuPressure { avg10: float64; avg60: float64; load1_per_cpu: float64; }
model Host {
  /** Status by local forge name; only config-only kinds currently report here. */
  forge_status?: Record<string>;
  image_report?: ImageReport;
  cpu_pressure?: CpuPressure | null;
  host: string; topology_source: string; topology: HostTopologyCpu[]; disk: DiskSpace[]; disk_writes?: DiskWrites; tests_pool: PoolView | null; lent_pool?: PoolView;
  @doc("Absent when the host has not reported a measurement.")
  state_volume?: StateVolumeSize;
  tla_cpus: uint32[]; general_cpus: uint32[]; cpus: Cpu[]; free_cpus: uint32[];
  free_memory_mib: uint64; usable_memory_mib: uint64; log_reserve_mib?: uint64; state: string | null;
  running: Admission[]; frozen: Admission[]; waiting: Waiting[];
  platform?: string; kinds?: string[]; available?: boolean; load?: uint64;
}
model DrainJob { id: string; name: string; host: string; running_s: uint64; cap_s: uint64; left_s: uint64; }
model Drain { jobs: DrainJob[]; idle_in_s: uint64; }
model Queue { queue_hold: QueueHold | null; drain: Drain; }
// queue-status uses the exec response envelope; jobs and logs are always empty.
model ClientQueueStatus {
  version: uint32; jobs: string[]; logs: string[]; cursor: uint64; progress: string; error: string | null; code: uint8;
  tla_policy: null; runs: null; series: null; recovering: uint64 | null; queue_hold: QueueHold | null; drain: Drain | null;
  /** The queue head's full waiting reason on each reported host. */
  head_waiting?: string;
  head_memory_split?: MemorySplit;
  elastic_targets?: ElasticGroupTarget[];
  switching_to: null; runner_version: null; runner_usage: null; runner_sha256: null;
}

model HistoryDisk { runs: uint64; series: uint64; used_bytes: uint64; cap_bytes: uint64; }
model SizeSpec { cpus: uint32; memory_mib: uint64; time_cap: string; may_borrow: boolean; disk_cap_mib: uint64 | null; }
model Sizes { small: SizeSpec; medium: SizeSpec; big: SizeSpec; }
model TlaPolicy { refuse_run: boolean; max_bytes: uint64; max_entries: uint64; history_factor: uint32; tlx_rev: string | null; jar_version: string | null; }
model ContactPolicy { silent_after: string; down_after: string; lost_grace: string; }
model HistoryPolicy { keep_runs: uint32; max_disk_mib: uint64; }
model DiskPolicy { min_free_mib: uint64; min_free_percent: uint64; device?: string; daily_write_warn?: uint64; }
model ToolsPolicy { max_size_bytes: uint64; }
model StoragePolicy { scratch_dir: string | null; }
model MetricRetention {
  /** Maximum age of raw samples, for example "14d". */
  raw_retention: string;
  /** Maximum age of minute rollups, for example "365d". */
  rollup_retention: string;
}
model ForgejoConfig {
  cpu_values: uint32[]; memory_values_gib: uint32[]; default_cpus: uint32; default_memory_gib: uint32;
  api_url: string; scope: string; repositories: string[]; poll_interval: string; token_file: string;
  freeze_ready?: string[]; freeze_cap?: string;
  priority: int32; ci_cap: string; grace: string; image: string; registration_file: string;
  config_dir: string; docker_socket: string; job_label: string | null; job_image: string;
  network: string | null; extra_hosts: string[]; ca_file: string | null; valid_volumes: string[];
}
@doc("The server also writes the deprecated constant `mode: \"limit\"` for older clients. Current clients ignore this compatibility field.")
model PoolConfig { cpus: uint32[]; }
model OverloadThresholds {
  window: string; live_percent: uint32; freeze_percent: uint32; unfreeze_percent: uint32;
}

model AdmitByHistory { cpu: boolean; cpu_profile?: boolean; cpu_profile_horizon?: string; memory: boolean; cpu_percentile: "median" | "p90" | "peak"; cpu_history_attempts: uint32; cpu_min_attempts: uint32; cpu_live_window: string; contention_host_pct?: uint32; contention_container_pct?: uint32; contention_pool_load_pct?: uint32; }
model AdmitByLoad { enabled: boolean; hold_pressure_pct: uint32; resume_pressure_pct: uint32; admit_below_load_pct?: uint32; target_load_pct?: uint32; contention_max_share?: float64; settle?: string; ramp_max?: string; start_confirm?: string; reserve_after?: string; warmup?: string; }
model CpuTopologyEntry { id: uint32; kind: string; core_id: uint32; siblings: uint32[]; }
model HostConfig {
  recovery_parallelism?: uint64;
  allow_privileged: boolean; tla_cpus: uint32[]; general_cpus: uint32[]; topology?: CpuTopologyEntry[];
  cpu_policy: string; cpu_mix: boolean; cpu_jobs: Record<string>;
  total_memory_mib: uint64; reserve_memory_mib: uint64; sizes: Sizes;
  tla: TlaPolicy; contact: ContactPolicy; history: HistoryPolicy; disk: DiskPolicy; tools: ToolsPolicy; storage?: StoragePolicy; metrics?: MetricRetention; image_keep_versions?: uint64; image_count_warn?: uint64;
  forgejo: ForgejoConfig | null; container_memory_cap_mib: uint64 | null; exclusive_container_memory_cap_mib?: uint64; may_borrow_tla: boolean; borrow_tla_max_cpus: uint32; tests_pool: PoolConfig | null;
  admit_by_load?: AdmitByLoad; admit_by_history?: AdmitByHistory; lend_tla_as_pool?: boolean; lend_ci_as_pool?: boolean; freeze_on_overload?: boolean;
  overload_freeze?: OverloadThresholds;
}
model ConfigHost { host: string; platform: string; kinds: string[]; config: HostConfig; }
model SingleConfig { host: string; loaded_ms: uint64; history: HistoryDisk; config: HostConfig; startup_fallback?: string | null; }
model MultiConfig { loaded_ms: uint64; volume_margin: uint64; history: HistoryDisk; hosts: ConfigHost[]; startup_fallback?: string | null; }
union ConfigResponse { SingleConfig, MultiConfig }

model HoldRequestBody { reason?: string; }
model QueueHoldResponse { queue_hold: QueueHold | null; }
