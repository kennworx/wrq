import { filesize } from "filesize";
import type { Job } from "../api/api";

/** A duration in seconds, as `45s`, `3m05s` or `2h10m`. */
export function dur(s: number): string {
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = Math.floor(s % 60);
  if (h) return `${h}h${String(m).padStart(2, "0")}m`;
  if (m) return `${m}m${String(r).padStart(2, "0")}s`;
  return `${r}s`;
}

/** The live CPU cell expires after two 20-second intervals. */
export function cpuReadingNote(elapsed: number, sampledAt: number | undefined, reason?: string): string | null {
  const age = sampledAt == null ? undefined : elapsed - sampledAt;
  if (age != null && age <= 40) return null;
  const last = age == null ? "" : `, last ${age} s ago`;
  return `no reading${last}: ${reason ?? (age == null ? "not sampled yet" : "sampler has not reported a recent reading")}`;
}

/** A count with one decimal and a unit once it passes a thousand: `999`, `1.5k`, `12.4M`; the CLI's `render` agrees. */
export function count(n: number): string {
  for (const [unit, suffix] of [[1e9, "B"], [1e6, "M"], [1e3, "k"]] as const) {
    if (n >= unit) return `${(Math.floor(n / (unit / 10)) / 10).toFixed(1)}${suffix}`;
  }
  return String(n);
}

/** Describe the containers represented by a usage sample, when known. */
export function usageContainers(n: number | null | undefined): string | null {
  return n == null ? null : `Usage: ${n} ${n === 1 ? "container" : "containers"}`;
}

/** CPU ids as runs: `0–3, 6`. */
export function idRuns(ids: number[]): string {
  const runs: string[] = [];
  const sorted = [...ids].sort((a, b) => a - b);
  for (let i = 0; i < sorted.length; ) {
    let j = i;
    while (sorted[j + 1] === sorted[j]! + 1) j++;
    runs.push(j > i ? `${sorted[i]}–${sorted[j]}` : String(sorted[i]));
    i = j + 1;
  }
  return runs.join(", ");
}

/** Where a job runs: the host and the CPU ids it is pinned to, or its pool allocation. */
export function slot(job: Pick<Job, "host" | "cpus" | "cpu_ids" | "pool_size" | "pool_lent">): string {
  if (job.pool_size != null) {
    const pool = job.pool_lent ? "tla" : "general";
    return `${job.host}:${pool} ${job.cpus} ${job.cpus === 1 ? "CPU" : "CPUs"}`;
  }
  const ids = idRuns(job.cpu_ids);
  return ids ? `${job.host} · ${ids}` : job.host;
}

/** The window over which a TLA check's rate is read. */
const RATE_WINDOW_S = 300;

/**
 * Distinct states found per minute, from a level series (`[running_s, depth, generated, distinct, queue]` rows):
 * the latest level against the earliest one in the last five minutes of running time.
 * Null before two levels, or when no running time separates them.
 */
export function ratePerMinute(levels: { 0: number; 3: number }[]): number | null {
  const last = levels[levels.length - 1];
  const first = last && levels.find((level) => level[0] >= last[0] - RATE_WINDOW_S);
  if (!last || !first || last[0] <= first[0]) return null;
  return ((last[3] - first[3]) / (last[0] - first[0])) * 60;
}

/** The last parts of a path: `wrq/w1189`. */
export const lastParts = (path: string, n = 2) => path.split("/").filter(Boolean).slice(-n).join("/");

/** A time of day: `05:54 PM`. */
export const clock = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** How long ago a time was, coarsely: `45s ago`, `5m ago`, `2h ago`, `3d ago`. */
export function ago(ms: number, now = Date.now()): string {
  const s = Math.max(0, Math.floor((now - ms) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86_400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86_400)}d ago`;
}

/** Bytes written or held, rounded down to a tenth: `1.5 GiB`; `—` when there is no number. */
export function writtenText(bytes: number | null | undefined): string {
  // A BigInt, so that filesize compares whole numbers: its logarithm picks the next unit a byte early.
  return Number.isFinite(bytes) ? filesize(BigInt(Math.floor(bytes!)), { standard: "iec", round: 1, roundingMethod: "floor" }) : "—";
}

/** Memory in GiB as `8 GiB`, `1.3 GiB` or, under one GiB, `128 MiB`; `—` when there is no number. */
export function gibText(gib: number): string {
  if (!Number.isFinite(gib)) return "—";
  const bytes = gib * 1024 ** 3;
  // `symbols`: filesize names every zero `B`.
  if (Math.round(gib * 1024) < 1024) return filesize(bytes, { standard: "iec", exponent: 2, round: 0, symbols: { B: "MiB" } });
  return filesize(Math.max(bytes, 1024 ** 3), { standard: "iec", round: 1 });
}

/** Memory in GiB as a bare number, two decimals at most: `8`, `1.3`, `0.13`. */
export const gibs = (gib: number): string => String(Number(gib.toFixed(2)));

/** Format a number with up to `digits` decimals, dropping trailing `.0`. */
export const trimZero = (n: number, digits = 1): string => n.toFixed(digits).replace(/\.0+$/, "");
