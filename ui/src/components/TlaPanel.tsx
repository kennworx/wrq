import type { ReactNode } from "react";
import type { JobDetail, TlaDetail } from "../api/api";
import { count, dur } from "../lib/format";
import { Badge, Card, Muted } from "./primitives";

/** The curve is thinned to about this many points, however long the series. */
const MAX_POINTS = 300;

/** At most `max` rows, evenly spread, the first and the last kept. Runs in time linear in `max`. */
function thin<T>(rows: T[], max: number): T[] {
  if (rows.length <= max) return rows;
  return Array.from({ length: max }, (_, i) => rows[Math.round((i * (rows.length - 1)) / (max - 1))] as T);
}

/**
 * The progress panel of a TLA or Quint job: counters, the growth curve, the estimate, the size and
 * its cap, and the probe's verdict at a pause. `comparison` is the slot for the comparison with
 * earlier runs (#88): it renders below the curve and the panel needs no other change.
 */
export function TlaPanel({ job, comparison }: { job: JobDetail; comparison?: ReactNode }) {
  const tla = job.tla;
  if (!tla) return null;
  const p = tla.progress;
  return (
    <Card title="Model checking progress" count={tla.levels.length ? `${tla.levels.length} levels` : undefined} actions={tla.levels.length ? <Resolution coarse={tla.coarse} /> : undefined}>
      <div className="space-y-4 p-4">
        <dl aria-label="counters" className="grid grid-cols-2 gap-x-6 gap-y-2 text-sm sm:grid-cols-4">
          <Counter label="Distinct" value={p && count(p.distinct)} />
          <Counter label="Generated" value={p && count(p.generated)} />
          <Counter label="Queue" value={p && count(p.queue)} />
          <Counter label="Depth" value={p && String(p.depth)} />
        </dl>
        <div aria-label="estimate" className="text-sm">
          <span className="text-zinc-500 dark:text-zinc-400">Estimate </span>
          <Estimate tla={tla} />
        </div>
        <Curve tla={tla} />
        {tla.autosymmetry === false && <p className="text-sm"><span className="text-zinc-500 dark:text-zinc-400">Checker </span>tlx · automatic symmetry off</p>}
        <Size job={job} running={tla.running_s} cap={tla.cap_s} />
        <Disk used={tla.disk_gib} cap={tla.disk_cap_gib} />
        <Probe job={job} probe={tla.probe} />
        {/* SLOT (#88): the comparison with earlier runs. Pass it as `comparison`. */}
        <div data-slot="comparison">{comparison}</div>
      </div>
    </Card>
  );
}

const Counter = ({ label, value }: { label: string; value: string | null | undefined }) => (
  <div>
    <dt className="text-[11px] font-semibold tracking-wider text-zinc-500 uppercase dark:text-zinc-400">{label}</dt>
    <dd className="mt-0.5 text-base font-medium tabular-nums">{value ?? "–"}</dd>
  </div>
);

function Resolution({ coarse }: { coarse: boolean }) {
  return (
    <span aria-label="resolution">
      {coarse ? <Badge tone="warn">coarse resolution: progress once a minute</Badge> : <Badge>fine resolution</Badge>}
    </span>
  );
}

export function Estimate({ tla }: { tla: Pick<TlaDetail, "progress" | "estimate_note"> }) {
  const e = tla.progress?.estimate;
  if (!e) return <span className="text-zinc-500 dark:text-zinc-400">none yet: no level reported</span>;
  if (e.state === "withheld") return <span className="text-zinc-500 dark:text-zinc-400">{tla.estimate_note ?? e.reason}</span>;
  return (
    <>
      <span className="font-medium tabular-nums">eta {dur(Math.ceil(e.eta_ms / 1000))}</span>
      {e.confidence === "coarse" && <span className="ml-1.5"><Badge tone="warn">coarse</Badge></span>}
    </>
  );
}

/** Distinct states and the queue against running time, as hand-drawn SVG lines. */
function Curve({ tla }: { tla: TlaDetail }) {
  if (tla.levels.length === 0) return <Muted>No levels yet: the engine has not reported one.</Muted>;
  const W = 400;
  const H = 80;
  const rows = thin(tla.levels, MAX_POINTS);
  const t0 = rows[0]![0];
  const span = Math.max(1, rows[rows.length - 1]![0] - t0);
  const top = Math.max(1, ...rows.map((r) => r[3]));
  const line = (pick: (r: TlaDetail["levels"][number]) => number) =>
    rows.map((r) => `${(((r[0] - t0) / span) * W).toFixed(1)},${(H - 2 - (pick(r) / top) * (H - 4)).toFixed(1)}`).join(" ");
  const dash = tla.coarse ? "4 3" : undefined;
  return (
    <div>
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" data-coarse={tla.coarse} className="h-20 w-full" role="img" aria-label="distinct states and queue over running time">
        <polyline data-series="distinct" points={line((r) => r[3])} fill="none" strokeWidth={1.5} strokeDasharray={dash} className="stroke-indigo-500 dark:stroke-indigo-400" vectorEffect="non-scaling-stroke" />
        <polyline data-series="queue" points={line((r) => r[4])} fill="none" strokeWidth={1.5} strokeDasharray={dash} className="stroke-amber-500 dark:stroke-amber-400" vectorEffect="non-scaling-stroke" />
      </svg>
      <div className="mt-1 flex gap-4 text-xs text-zinc-500 dark:text-zinc-400">
        <span><span className="text-indigo-500 dark:text-indigo-400">━</span> distinct</span>
        <span><span className="text-amber-500 dark:text-amber-400">━</span> queue</span>
        <span className="ml-auto tabular-nums">{dur(t0)} – {dur(t0 + span)}</span>
      </div>
    </div>
  );
}

/** The size, its time cap, and how much of the cap the run has used: its running time over all attempts, as the cap counts it. */
function Size({ job, running, cap }: { job: JobDetail; running: number; cap: number }) {
  const enforced = job.enforced_cap_s ?? cap;
  const used = enforced > 0 ? Math.min(1, running / enforced) : 0;
  return (
    <div aria-label="size" className="text-sm">
      <div className="flex flex-wrap items-baseline gap-x-2">
        <span className="text-zinc-500 dark:text-zinc-400">Size </span>
        <span className="font-medium">{job.size ?? "unknown"}</span>
        <span className="tabular-nums">· cap {dur(enforced)}{job.enforced_cap_s != null && job.cap_s != null && ` (size ${job.size ?? "unknown"}: ${dur(job.cap_s)})`}</span>
        <span className="text-xs text-zinc-500 tabular-nums dark:text-zinc-400">{dur(running)} running</span>
      </div>
      <div className="mt-1.5 h-1.5 rounded-full bg-zinc-100 dark:bg-zinc-800">
        <div data-used={used} className={`h-1.5 rounded-full ${used >= 1 ? "bg-red-500" : "bg-sky-500"}`} style={{ width: `${used * 100}%` }} />
      </div>
    </div>
  );
}

/** The engine's data on disk against the disk cap of the size, where the supervisor stops the engine; nothing for a size without a cap. */
function Disk({ used, cap }: { used?: number | null; cap?: number | null }) {
  if (cap == null || used == null) return null;
  const share = cap > 0 ? Math.min(1, used / cap) : 0;
  return (
    <div aria-label="disk" className="text-sm">
      <div className="flex flex-wrap items-baseline gap-x-2">
        <span className="text-zinc-500 dark:text-zinc-400">Disk </span>
        <span className="font-medium tabular-nums">{used.toFixed(1)} GiB</span>
        <span className="tabular-nums">· cap {cap.toFixed(1)} GiB</span>
      </div>
      <div className="mt-1.5 h-1.5 rounded-full bg-zinc-100 dark:bg-zinc-800">
        <div data-used={share} className={`h-1.5 rounded-full ${share >= 1 ? "bg-red-500" : "bg-sky-500"}`} style={{ width: `${share * 100}%` }} />
      </div>
    </div>
  );
}

/** The probe's report, shown when the run paused at its cap. */
function Probe({ job, probe }: { job: JobDetail; probe: TlaDetail["probe"] }) {
  if (job.state !== "paused") return null;
  if (!probe) return <Muted>Probe unavailable.</Muted>;
  return <ProbeVerdict probe={probe} />;
}

/** The probe's verdict on the queue of a run that stopped at its cap. */
export function ProbeVerdict({ probe }: { probe: NonNullable<TlaDetail["probe"]> }) {
  return (
    <div aria-label="probe" className="flex flex-wrap items-center gap-2 text-sm">
      <Badge tone={probe.expanding ? "warn" : "neutral"}>{probe.expanding ? "more time likely needed" : "queue below probe thresholds"}</Badge>
      <span className="text-zinc-600 dark:text-zinc-300">
        queue {probe.queue_percent}% of distinct states, growth {probe.growth_percent == null ? "unknown" : `${probe.growth_percent}% of distinct states`}
      </span>
    </div>
  );
}
