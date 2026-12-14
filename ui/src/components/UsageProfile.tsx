import { Fragment } from "react";
import type { UsageProfile as Profile, UsageStep } from "../api/api";
import { dur } from "../lib/format";
import { Card } from "./primitives";

const number = (n: number) => Number(n.toFixed(2));
const names = (items: [string, number][]) => items.map(([id, attempt]) => `${id} attempt ${attempt + 1}`).join(", ");

export function UsageProfile({ profile, unavailable, declared, admitted, liveCpu }: { profile?: Profile | null; unavailable?: string; declared: number; admitted?: number | null; liveCpu?: number }) {
  if (!profile && !unavailable) return null;
  const position = profile?.position;
  const steps = profile?.steps ?? [];
  const own = profile?.own_steps ?? [];
  const all = steps.concat(own);
  const end = all.reduce((value, step) => Math.max(value, step.elapsed_s + 10), Math.max(10, position?.elapsed_s ?? 0));
  const max = all.reduce((value, step) => Math.max(value, step.cpu), Math.max(1, declared, liveCpu ?? 0));
  const x = (s: number) => 40 + s / end * 350;
  const y = (cpu: number) => 130 - cpu / max * 110;
  const lines = (series: UsageStep[], color: string, width: number) => series.map((step) => <line key={step.elapsed_s} x1={x(step.elapsed_s)} x2={x(step.elapsed_s + 10)} y1={y(step.cpu)} y2={y(step.cpu)} className={color} strokeWidth={width} vectorEffect="non-scaling-stroke"><title>{`${dur(step.elapsed_s)}: ${number(step.cpu)} CPUs, ${step.attempts} attempts`}</title></line>);
  return <Card title="CPU usage profile">
    <div className="space-y-2 p-4 text-sm">
      {unavailable && <p>{unavailable}</p>}
      {profile && <>
        <p>Median of {profile.attempts_used} earlier eligible attempts · coverage: {profile.coverage}.</p>
        {profile.missing_attempts.length > 0 && <p>Missing samples: {names(profile.missing_attempts)}.</p>}
        {profile.partial_attempts.length > 0 && <p>Partial samples: {names(profile.partial_attempts)}.</p>}
        {profile.reason && <p>{profile.reason}</p>}
        {admitted != null && admitted !== declared && <p>Asked {declared} CPUs, got {admitted}.</p>}
        {(steps.length > 0 || own.length > 0) && <>
          <div className="relative">
          <svg viewBox="0 0 400 160" preserveAspectRatio="none" className="h-48 w-full" role="img" aria-label="CPU usage profile: CPUs by time since start">
            <line x1="40" x2="390" y1={y(declared)} y2={y(declared)} className="stroke-red-400" strokeDasharray="4 3" vectorEffect="non-scaling-stroke" />
            <line x1="40" x2="390" y1="130" y2="130" className="stroke-zinc-400" vectorEffect="non-scaling-stroke" />
            {lines(steps, "stroke-indigo-500", 5)}{lines(own, "stroke-emerald-500", 2)}
            {position && <line x1={x(position.elapsed_s)} x2={x(position.elapsed_s)} y1="20" y2="130" className="stroke-sky-500" strokeDasharray="3 3" vectorEffect="non-scaling-stroke" />}
            {position && liveCpu != null && <circle cx={x(position.elapsed_s)} cy={y(liveCpu)} r="3" className="fill-sky-500" />}
          </svg>
          <div aria-hidden="true" className="pointer-events-none absolute inset-0 text-[11px] text-zinc-500">
            <span className="absolute right-[91%] top-[8%]">{number(max)}</span>
            <span className="absolute right-[91%] top-[76%]">0</span>
            <span className="absolute left-[10%] top-[85%]">0s</span>
            <span className="absolute right-[2.5%] top-[85%]">{dur(end)}</span>
          </div>
          </div>
          <p className="text-xs text-zinc-500 dark:text-zinc-400">Time since start · CPUs. <span className="text-indigo-500">■</span> Typical · <span className="text-red-400">- -</span> declared {declared} CPUs{own.length > 0 && <> · <span className="text-emerald-500">■</span> This run</>}</p>
        </>}
        {position && <p>At {dur(position.elapsed_s)}: typical {position.cpu_now == null ? "unavailable" : `${number(position.cpu_now)} CPUs`} · live CPU {liveCpu == null ? "unavailable" : `${number(liveCpu)} CPUs`}. Expected next 5 min: mean {number(position.expected_mean)}, max {number(position.expected_max)} CPUs.</p>}
        {(steps.length > 0 || own.length > 0) && <details>
          <summary className="cursor-pointer text-indigo-600 dark:text-indigo-400">Show profile data</summary>
          {steps.length > 0 && <StepTable title="Typical CPU steps" steps={steps} />}
          {own.length > 0 && <StepTable title="This run CPU steps" steps={own} />}
        </details>}
      </>}
    </div>
  </Card>;
}

function StepTable({ title, steps }: { title: string; steps: UsageStep[] }) {
  let end = 0;
  return <table className="mt-2 text-left text-sm">
    <caption className="text-left font-medium">{title}</caption>
    <thead><tr><th className="pr-4" scope="col">Time since start</th><th className="pr-4" scope="col">CPUs</th><th scope="col">Attempts</th></tr></thead>
    <tbody>{steps.map((step) => {
      const gap = end < step.elapsed_s ? [end, step.elapsed_s] : null;
      end = step.elapsed_s + 10;
      return <Fragment key={step.elapsed_s}>
        {gap && <tr><td>{dur(gap[0]!)}–{dur(gap[1]!)}</td><td colSpan={2}>No samples</td></tr>}
        <tr><td>{dur(step.elapsed_s)}–{dur(end)}</td><td>{number(step.cpu)}</td><td>{step.attempts}</td></tr>
      </Fragment>;
    })}</tbody>
  </table>;
}
