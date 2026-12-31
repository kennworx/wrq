import "@typespec/http";
using TypeSpec.Http;
namespace Wrq;

model StatsSpread { median: float64; p95: float64; max: float64; }
model StatsNumbers {
  runs: uint64; outcomes: Record<uint64>; declared_gib: float64; peak_max_gib: float64;
  peak_median_gib: float64; peak_p95_gib: float64; ratio: float64 | null; cpus: float64;
  peak_cpus_max: float64; running_s: StatsSpread; cap_s: uint64 | null;
  wait_s: StatsSpread | null; waste_gib_h: float64;
}
model StatsName { kind: string; name: string; forge_name?: string; latest_job: string; ...StatsNumbers; }
model StatsOverview {
  kind: string; project: string; name: string | null; latest_job: string;
  ...OmitProperties<StatsNumbers, "declared_gib" | "peak_max_gib" | "peak_median_gib" | "peak_p95_gib">;
  declared_gib: float64 | null; peak_max_gib: float64 | null;
  peak_median_gib: float64 | null; peak_p95_gib: float64 | null;
}
model StatsSize { size: string; ...StatsNumbers; }
model StatsTotals {
  runs: uint64; reserved_gib_h: float64; used_gib_h: float64; unused_share: float64 | null;
  reserved_cpu_h: float64; used_cpu_h: float64; idle_cpu_h: float64; cpus: uint64;
  hours: float64; memory_bound: float64; cpu_bound: float64;
}
model StatsChoices { projects: string[]; kinds: string[]; truncated: boolean; }
model StatsGauge { mean: float64; max: float64; }
model StatsAllocation {
  host: string; scope: string; @format("date-time") since: string; used_cpu_millis: StatsGauge; used_memory: StatsGauge;
  declared_cpus: StatsGauge; declared_memory_mib: StatsGauge;
  ratio: StatsGauge | null; cpu_waiting: StatsGauge | null; memory_waiting: StatsGauge | null;
  reclaims: uint64; failed_reclaims?: uint64; freezes: uint64; frozen_usec: uint64;
  brake_held_ms?: uint64; brake_held_admissions?: uint64;
  overbooked_ms?: uint64; overbooked_admissions?: uint64;
}
model StatsSampleHost { host: string | null; @format("date-time") since: string; }
model StatsHostTotal { host: string | null; cpu_hours: float64; memory_gib_hours: float64; throttled_seconds: float64 | null; }
model StatsPoolTotal {
  ...OmitProperties<StatsHostTotal, "host">;
  host: string; pool: string;
  @doc("First included sample timestamp or overlapping rollup minute start.") @format("date-time") since: string;
}
model StatsMetrics {
  host_totals: StatsHostTotal[]; sampled_memory_gib_h: float64 | null;
  @doc("Sampled figures by host and named pool. An absent pool has no attributed data, not zero use.")
  pool_totals?: StatsPoolTotal[];
  @format("date-time") samples_since: string | null;
  @format("date-time") allocations_since: string | null;
  sample_hosts: StatsSampleHost[];
  throttled_seconds: float64 | null; allocations: StatsAllocation[];
}
model StatsForge { forge_name: string; runs: uint64; outcomes: Record<uint64>; }
model RunnerPathCpu { path: string; cpu_us: uint64; }
model RunnerUsageWindow {
  minutes: uint64; process_cpu_ms: uint64; exited_cpu_ms: uint64;
  thread_groups: RunnerThreadCpu[]; top_paths: RunnerPathCpu[];
}
model StatsRunnerUsage { hour: RunnerUsageWindow; day: RunnerUsageWindow; }
model Stats {
  runner_usage?: StatsRunnerUsage;
  ci_by_forge?: StatsForge[];
  window: string; runs: uint64; names: StatsName[]; overview: StatsOverview[]; sizes: StatsSize[];
  totals: StatsTotals; choices: StatsChoices; metrics: StatsMetrics | null;
}

model RunKey { project: string; job: string; configuration: string; }
model RunReference { spec_hash: string | null; config_hash: string | null; }
model HistoryJob { ...OmitProperties<JobListRecord, "cpu_series">; peak_mem_gib: float64; }
model History { total: uint64; jobs: HistoryJob[]; }

/** A replay cursor names the next record sequence and UTF-8 byte offset within it. */
model ReplayCursor { seq: uint64; offset: uint64; }
