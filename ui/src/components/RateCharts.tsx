import { useState } from "react";
import type { TlaDetail } from "../api/api";
import { count, dur } from "../lib/format";
import { Card, Muted } from "./primitives";

/** A point of the rate curve: minutes of running time, then generated, distinct and queue growth per minute. */
export type RatePoint = [number, number, number, number];

const SERIES = [
  { at: 1, title: "Generated", label: "generated", signed: false },
  { at: 2, title: "Distinct", label: "distinct", signed: false },
  { at: 3, title: "Queue growth", label: "queue growth", signed: true },
] as const;

const W = 320;
const H = 120;
const PAD = 4;

/** How often the engine prints progress, in seconds: the wait for a second level (tlx every 10 s, TLC once a minute). */
const FINE_S = 10;
const COARSE_S = 60;

/**
 * Rates per minute between each pair of level rows `[running_s, depth, generated, distinct, queue]`, at the later
 * row's minute: the difference of the totals over the difference of minutes, as tlcq's `perMinute` does.
 */
export function perMinute(levels: TlaDetail["levels"]): RatePoint[] {
  return levels.slice(1).map((row, i) => {
    const before = levels[i]!;
    const minutes = (row[0] - before[0]) / 60 || 1;
    return [row[0] / 60, (row[2] - before[2]) / minutes, (row[3] - before[3]) / minutes, (row[4] - before[4]) / minutes];
  });
}

/** A rate as `12.4M` (with a sign when `signed`, the minus a real minus sign). */
const rate = (v: number, signed: boolean) => `${signed ? (v < 0 ? "−" : "+") : ""}${count(Math.round(Math.abs(v)))}`;

/** The rate charts of a TLA or Quint job, in the place of the Steps card: the card says why when it has no rate yet. */
export function RateCard({ tla }: { tla: TlaDetail }) {
  const [hover, setHover] = useState<number | null>(null);
  const points = perMinute(tla.levels);
  const now = points[points.length - 1];
  return (
    <Card title="Rate">
      {now ? (
        <div className="space-y-4 p-4">
          <p aria-label="current rates" className="text-sm tabular-nums">
            {SERIES.map((s, i) => (
              <span key={s.at}>
                {i > 0 && <span className="text-zinc-400"> · </span>}
                <span className="font-medium">{rate(now[s.at], s.signed)}</span> <span className="text-zinc-500 dark:text-zinc-400">{s.label}</span>
              </span>
            ))}
            <span className="text-zinc-500 dark:text-zinc-400"> /min</span>
          </p>
          <div className="grid gap-4 md:grid-cols-3">
            {SERIES.map((s) => (
              <Chart key={s.at} points={points} resumes={tla.resumes ?? []} {...s} hover={hover} onHover={setHover} />
            ))}
          </div>
        </div>
      ) : (
        <p className="px-4 py-3 text-sm text-zinc-500">Rate appears after the second level (about {tla.coarse ? COARSE_S : FINE_S} s)</p>
      )}
    </Card>
  );
}

/** One rate over the run: its own axis, a 2 px line, a dashed zero line below zero, a marker at each resume. */
function Chart({ points, resumes, at, title, label, signed, hover, onHover }: { points: RatePoint[]; resumes: number[]; at: 1 | 2 | 3; title: string; label: string; signed: boolean; hover: number | null; onHover: (i: number | null) => void }) {
  const xs = points.map((p) => p[0]);
  const ys = points.map((p) => p[at]);
  const x0 = xs[0]!;
  const x1 = xs[xs.length - 1]!;
  const lo = Math.min(...ys, 0);
  const hi = Math.max(...ys, 0);
  const x = (v: number) => PAD + ((v - x0) / (x1 - x0 || 1)) * (W - 2 * PAD);
  const y = (v: number) => H - PAD - ((v - lo) / (hi - lo || 1)) * (H - 2 * PAD);
  const p = points[hover ?? points.length - 1];
  const value = (v: number) => rate(v, signed);
  return (
    <figure className="min-w-0" data-chart={label}>
      <figcaption className="mb-1 flex items-baseline justify-between text-xs">
        <span className="font-semibold text-zinc-700 dark:text-zinc-200">
          {title} <span className="font-normal text-zinc-500">/min</span>
        </span>
        <span data-latest className="text-zinc-700 tabular-nums dark:text-zinc-200">{p ? value(p[at]) : ""}</span>
      </figcaption>
      <div className="relative">
        <svg
          viewBox={`0 0 ${W} ${H}`}
          preserveAspectRatio="none"
          className="block h-28 w-full text-indigo-500 dark:text-indigo-400"
          role="img"
          aria-label={`${label} per minute over the run, now ${value(ys[ys.length - 1]!)}`}
          onMouseMove={(e) => {
            const box = e.currentTarget.getBoundingClientRect();
            const minute = x0 + ((e.clientX - box.left) / (box.width || 1)) * (x1 - x0);
            let best = 0;
            xs.forEach((v, i) => {
              if (Math.abs(v - minute) < Math.abs(xs[best]! - minute)) best = i;
            });
            onHover(best);
          }}
          onMouseLeave={() => onHover(null)}
        >
          <line x1={0} x2={W} y1={H - PAD} y2={H - PAD} className="stroke-zinc-200 dark:stroke-zinc-700" vectorEffect="non-scaling-stroke" />
          {lo < 0 && <line data-zero x1={0} x2={W} y1={y(0)} y2={y(0)} className="stroke-zinc-300 dark:stroke-zinc-600" vectorEffect="non-scaling-stroke" strokeDasharray="4 3" />}
          {resumes
            .filter((m) => m / 60 > x0 && m / 60 < x1)
            .map((m) => (
              <line key={m} data-marker="resume" x1={x(m / 60)} x2={x(m / 60)} y1={0} y2={H} className="stroke-amber-400 dark:stroke-amber-500" vectorEffect="non-scaling-stroke" strokeWidth={1}>
                <title>{`resumed at ${dur(m)}`}</title>
              </line>
            ))}
          <polyline data-line points={points.map((q) => `${x(q[0]).toFixed(1)},${y(q[at]).toFixed(1)}`).join(" ")} fill="none" stroke="currentColor" strokeWidth={2} vectorEffect="non-scaling-stroke" strokeLinejoin="round" />
          {p && hover != null && <line x1={x(p[0])} x2={x(p[0])} y1={0} y2={H} className="stroke-zinc-400 dark:stroke-zinc-500" vectorEffect="non-scaling-stroke" />}
        </svg>
        {p && hover != null && (
          <div
            role="tooltip"
            className={`pointer-events-none absolute top-1 z-10 rounded-md border border-zinc-200 bg-white px-2 py-1 text-xs whitespace-nowrap shadow-md tabular-nums dark:border-zinc-700 dark:bg-zinc-900 ${x(p[0]) > W * 0.6 ? "-translate-x-[calc(100%+8px)]" : "translate-x-2"}`}
            style={{ left: `${(x(p[0]) / W) * 100}%` }}
          >
            {rate(p[at], true)} {label} /min at {dur(Math.round(p[0] * 60))}
          </div>
        )}
      </div>
      <Muted className="mt-0.5 flex justify-between text-[11px] tabular-nums">
        <span data-min>{lo < 0 ? `min ${rate(lo, true)}` : "0"}</span>
        <span data-max>max {rate(hi, signed)}</span>
      </Muted>
    </figure>
  );
}
