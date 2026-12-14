import clsx from "clsx";
import { useState } from "react";
import { type ComparisonAnswer, type HistorySpread, type JobDetail, type RunEntry } from "../api/api";
import { useComparisonQuery, useRunsQuery, useRunSeriesQueries } from "../api/queries";
import { line, outcomeWord, ownPoints, reached, seriesPoints, stepped, value, versus, type Metric, type Point } from "../lib/comparison";
import { ago, count, dur, gibText } from "../lib/format";
import { Badge, Button, Muted, Table, Td } from "./primitives";

/** How many of the newest comparable complete runs are compared by default: the runs the estimate rests on. */
const DEFAULT_RUNS = 5;
/** Neither the headline nor the run list changes fast: they are read again this often, in ms. */

const METRICS: { metric: Metric; title: string; unit: (v: number) => string }[] = [
  { metric: "seconds", title: "Time to level", unit: (v) => dur(Math.round(v)) },
  { metric: "size", title: "Level size", unit: (v) => count(Math.round(v)) },
  { metric: "memory", title: "Memory", unit: gibText },
  { metric: "disk", title: "Disk", unit: gibText },
];

/** The colours of the earlier runs in the order chosen; this run is always indigo and heavier. */
const COLOURS = ["text-emerald-500", "text-amber-500", "text-sky-500", "text-rose-500", "text-violet-500", "text-teal-500", "text-orange-500", "text-lime-600"];

const W = 400;
const H = 120;
const PAD = 4;

/** The comparison of a TLA job with earlier runs of its configuration (#88): fills the progress panel's slot. */
export function Comparison({ job }: { job: JobDetail }) {
  const run = job.tla?.run;
  if (!job.tla || !run?.configuration) return null;
  return <Compared job={job} tla={job.tla} id={run.id} query={new URLSearchParams({ project: job.source.project, job: job.name, configuration: run.configuration, ...(run.spec_hash ? { spec: run.spec_hash } : {}), ...(run.config_hash ? { config: run.config_hash } : {}) }).toString()} />;
}

function Compared({ job, tla, id, query }: { job: JobDetail; tla: NonNullable<JobDetail["tla"]>; id: string; query: string }) {
  const [metric, setMetric] = useState<Metric>("seconds");
  const [picked, setPicked] = useState<Record<string, boolean>>({});
  const live = job.state === "running";
  const headline = useComparisonQuery(job.id, live);
  const list = useRunsQuery(query);
  const earlier = (list.data?.runs ?? []).filter((entry) => entry.run !== id);
  const defaults = new Set(earlier.filter((entry) => entry.complete && entry.comparable).slice(0, DEFAULT_RUNS).map((entry) => entry.run));
  const chosen = earlier.filter((entry) => picked[entry.run] ?? defaults.has(entry.run));
  const series = useRunSeriesQueries(chosen);
  const own = ownPoints(tla.levels, tla.coarse);
  const shapes = chosen.map((entry, i) => ({ entry, colour: COLOURS[i % COLOURS.length]!, points: seriesPoints(series[i]?.data?.series ?? []), loaded: series[i]?.isSuccess ?? false, dropped: series[i]?.isError ?? false }));
  return (
    <section aria-label="comparison" className="space-y-3 border-t border-zinc-200 pt-4 dark:border-zinc-800">
      <h3 className="text-sm font-semibold">Earlier runs of this configuration</h3>
      {live && <Headline answer={headline.data} />}
      {list.isError && <Muted>The run history could not be read: {list.error.message}</Muted>}
      {list.isSuccess && earlier.length === 0 && <Muted>No earlier run of this configuration.</Muted>}
      {earlier.length > 0 && (
        <>
          <Runs runs={earlier} shapes={shapes} onToggle={(run, on) => setPicked({ ...picked, [run]: on })} />
          <div className="flex flex-wrap items-center gap-2">
            {METRICS.map((m) => (
              <Button key={m.metric} active={metric === m.metric} aria-pressed={metric === m.metric} onClick={() => setMetric(m.metric)}>
                {m.title}
              </Button>
            ))}
          </div>
          <Overlay metric={metric} own={own} shapes={shapes} />
          <AtLevel own={own} shapes={shapes} />
        </>
      )}
    </section>
  );
}

type Shape = { entry: RunEntry; colour: string; points: Point[]; loaded: boolean; dropped: boolean };

/** The estimate from the earlier runs: the coordinator's own line, then the peaks it expects. */
function Headline({ answer }: { answer: ComparisonAnswer | undefined }) {
  if (!answer) return null;
  const comparison = answer.comparison;
  if (!comparison) return <Muted>No estimate yet: the run has not reached a level.</Muted>;
  const estimate = comparison.estimate;
  return (
    <div aria-label="history estimate" className="space-y-1 text-sm">
      <div className="font-medium tabular-nums">{answer.text}</div>
      {estimate.state === "eta" && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-zinc-600 tabular-nums dark:text-zinc-300">
          <span>
            Peak memory {estimate.peak_memory ? spread(estimate.peak_memory, estimate.runs) : "unknown"}
          </span>
          <span>Peak disk {estimate.peak_disk ? spread(estimate.peak_disk, estimate.runs) : "unknown"}</span>
          <span>Rests on {estimate.runs} {estimate.runs === 1 ? "run" : "runs"}</span>
          {estimate.coarse && <Badge tone="warn">coarse</Badge>}
        </div>
      )}
    </div>
  );
}

/** A byte spread as `12.3 GiB ±1.2 GiB`; with one run, or runs that agree, there is no spread to show. */
function spread(s: HistorySpread, runs: number): string {
  const gib = 1024 ** 3;
  return runs > 1 && s.half > 0 ? `${gibText(s.mid / gib)} ±${gibText(s.half / gib)}` : gibText(s.mid / gib);
}

/** The selector: every earlier run with its totals, the ones not comparable marked, a tick to draw it. */
function Runs({ runs, shapes, onToggle }: { runs: RunEntry[]; shapes: Shape[]; onToggle: (run: string, on: boolean) => void }) {
  const drawn = new Map(shapes.map((shape) => [shape.entry.run, shape]));
  return (
    <Table head={["", "Run", "Outcome", "Running", "Peak memory", "Peak disk", ""]} compact>
      {runs.map((entry) => {
        const shape = drawn.get(entry.run);
        const on = shape != null;
        return (
          <tr key={entry.run} data-run={entry.run} data-comparable={entry.comparable}>
            <Td className="py-1.5">
              <input type="checkbox" aria-label={`compare with run ${entry.run}`} checked={on} onChange={(e) => onToggle(entry.run, e.target.checked)} />
            </Td>
            <Td className="py-1.5 text-xs">
              <span className={clsx("mr-1.5", shape?.colour ?? "text-zinc-300")}>━</span>
              <span title={entry.run}>{ago(entry.ended_ms)}</span>
            </Td>
            <Td className="py-1.5 text-xs">{outcomeWord(entry.outcome)}{!entry.complete && " (partial)"}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{dur(Math.round(entry.running_ms / 1000))}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{entry.peak_memory ? gibText(entry.peak_memory / 1024 ** 3) : "–"}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{entry.peak_disk ? gibText(entry.peak_disk / 1024 ** 3) : "–"}</Td>
            <Td className="py-1.5 text-xs">
              {!entry.comparable && <Badge tone="warn">not comparable: the spec or configuration changed</Badge>}
              {entry.comparable && !entry.complete && <Badge>partial</Badge>}
              {shape?.dropped && <Badge tone="bad">series dropped by retention</Badge>}
            </Td>
          </tr>
        );
      })}
    </Table>
  );
}

/** This run and the chosen ones over the levels, for one metric; a coarse series is drawn as steps and says so. */
function Overlay({ metric, own, shapes }: { metric: Metric; own: Point[]; shapes: Shape[] }) {
  const info = METRICS.find((m) => m.metric === metric)!;
  const lines = [
    { key: "this run", colour: "text-indigo-500", width: 2.5, dash: undefined, steps: stepped(own), rows: line(own, metric, stepped(own)) },
    ...shapes.map((s) => ({ key: s.entry.run, colour: s.colour, width: 1.5, dash: s.entry.comparable ? undefined : "4 3", steps: stepped(s.points), rows: line(s.points, metric, stepped(s.points)) })),
  ];
  const all = lines.flatMap((l) => l.rows);
  const drawn = lines.filter((l) => l.rows.length > 0);
  if (all.length === 0) return <Muted>{info.title} has no sample yet.</Muted>;
  const x1 = Math.max(...all.map((r) => r[0]));
  const y1 = Math.max(...all.map((r) => r[1]), Number.MIN_VALUE);
  const x = (v: number) => PAD + (v / (x1 || 1)) * (W - 2 * PAD);
  const y = (v: number) => H - PAD - (v / y1) * (H - 2 * PAD);
  return (
    <figure data-metric={metric}>
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" className="block h-32 w-full" role="img" aria-label={`${info.title} by level, this run against ${shapes.length} earlier ${shapes.length === 1 ? "run" : "runs"}`}>
        <line x1={0} x2={W} y1={H - PAD} y2={H - PAD} className="stroke-zinc-200 dark:stroke-zinc-700" vectorEffect="non-scaling-stroke" />
        {drawn.map((l) => (
          <polyline key={l.key} data-line={l.key} data-steps={l.steps} points={l.rows.map(([d, v]) => `${x(d).toFixed(1)},${y(v).toFixed(1)}`).join(" ")} fill="none" stroke="currentColor" strokeWidth={l.width} strokeDasharray={l.dash} strokeLinejoin="round" vectorEffect="non-scaling-stroke" className={l.colour} />
        ))}
      </svg>
      <Muted className="mt-0.5 flex justify-between tabular-nums">
        <span>level 1 – {x1}</span>
        <span>max {info.unit(y1)}</span>
      </Muted>
      {drawn.some((l) => l.steps) && <Muted>Drawn as steps where a record covers several levels or progress comes once a minute; no point is invented between, and a level size there is the average over the levels the record covers.</Muted>}
    </figure>
  );
}

/** Each chosen run at the level this run has reached: when it got there, the difference and ratio, and what it held. */
function AtLevel({ own, shapes }: { own: Point[]; shapes: Shape[] }) {
  const now = own[own.length - 1];
  if (!now || shapes.length === 0) return null;
  /** New states per level; `≈` where a record covers several levels and this is their average. */
  const size = (p: Point) => `${p.from < p.depth ? "≈" : ""}${count(Math.round(value(p, "size") ?? 0))}`;
  const memory = (p: Point | undefined) => (p?.memory == null ? "–" : gibText(p.memory));
  return (
    <Table head={[`At level ${now.depth}`, "Time", "Difference", "Ratio", "Level size", "Memory", "Disk"]} compact>
      <tr data-row="this run">
        <Td className="py-1.5 text-xs font-medium">this run</Td>
        <Td className="py-1.5 text-xs tabular-nums">{dur(Math.round(now.seconds))}</Td>
        <Td className="py-1.5 text-xs">–</Td>
        <Td className="py-1.5 text-xs">–</Td>
        <Td className="py-1.5 text-xs tabular-nums">{size(now)}</Td>
        <Td className="py-1.5 text-xs tabular-nums">{memory(now)}</Td>
        <Td className="py-1.5 text-xs tabular-nums">{gibText(now.disk)}</Td>
      </tr>
      {shapes.map((s) => {
        const then = reached(s.points, now.depth);
        const against = versus(now, then);
        return (
          <tr key={s.entry.run} data-row={s.entry.run}>
            <Td className="py-1.5 text-xs"><span className={clsx("mr-1.5", s.colour)}>━</span>{ago(s.entry.ended_ms)}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{then ? dur(Math.round(then.seconds)) : s.dropped ? "no series" : s.loaded ? "not reached" : "…"}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{against ? `${against.difference < 0 ? "−" : "+"}${dur(Math.round(Math.abs(against.difference)))}` : "–"}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{against ? `×${against.ratio.toFixed(2)}` : "–"}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{then ? size(then) : "–"}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{memory(then)}</Td>
            <Td className="py-1.5 text-xs tabular-nums">{then ? gibText(then.disk) : "–"}</Td>
          </tr>
        );
      })}
    </Table>
  );
}
