import { type Job, type TlaDetail } from "../api/api";
import { useModelDetail } from "../api/queries";
export { useModelDetail };
import { clock, count, cpuReadingNote, dur, ratePerMinute, slot, trimZero, writtenText } from "../lib/format";
import { JobCell, JobMeta, JobTitle } from "./JobCell";
import { JobControls } from "./JobControls";
import { navigate } from "../lib/router";
import { Badge, Card, Empty, Muted, Table, Td, usePhoneLayout } from "./primitives";

const dash = <span className="text-zinc-400">—</span>;

function HostBadge({ job }: { job: Job }) {
  const tone = job.pool_lent || job.kind !== "container" ? "warn" : "info";
  const label = job.host ?? slot(job);
  return <span title={slot(job)}><Badge tone={tone}>{label}</Badge></span>;
}

function MemDiskStats({ job, inline }: { job: Job; inline?: boolean }) {
  const cls = inline
    ? "text-xs tabular-nums text-zinc-500 dark:text-zinc-400 whitespace-nowrap"
    : "mt-1 text-xs tabular-nums text-zinc-500 dark:text-zinc-400 whitespace-nowrap";
  return (
    <span className={cls}>
      mem {trimZero(job.mem_gib)} GiB · disk {writtenText(job.written_bytes)}
      {job.memory_note && <span> · {job.memory_note}</span>}
    </span>
  );
}

function CpuUsage({ job, duration, since, compact }: { job: Job; duration: string; since: string; compact: boolean }) {
  const series = job.cpu_series ?? [];
  const first = series.at(0);
  const latest = series.at(-1);
  const unavailable = cpuReadingNote(job.elapsed_s, latest?.t, job.cpu_reading_reason);
  const durEl = <span className="text-xs font-semibold tabular-nums text-zinc-900 dark:text-zinc-100 whitespace-nowrap" title={`since ${since}`}>{duration}</span>;
  if (!first || !latest || unavailable) {
    return (
      <div className={compact ? "w-28" : "min-w-44"}>
        <div className="flex items-baseline justify-between gap-2">
          <Muted className="truncate">{unavailable}</Muted>
          {durEl}
        </div>
      </div>
    );
  }
  const limit = job.cpus;
  const unit = limit === 1 ? "CPU" : "CPUs";
  const max = Math.max(limit, ...series.map(({ cpu }) => cpu));
  const span = latest.t - first.t;
  const y = (cores: number) => 28 - (cores / max) * 26;
  const points = series.map(({ t, cpu }) => `${span > 0 ? 2 + (t - first.t) / span * 96 : 98},${y(cpu)}`).join(" ");
  const cpuText = compact ? `${trimZero(latest.cpu)}/${limit}` : `${trimZero(latest.cpu)} of ${limit} ${unit}`;
  return (
    <div className={compact ? "w-28" : "min-w-52"}>
      <div className="flex items-baseline justify-between gap-2 tabular-nums">
        <span className="text-xs text-zinc-700 dark:text-zinc-300 whitespace-nowrap">{cpuText}</span>
        {durEl}
      </div>
      <svg viewBox="0 0 100 30" preserveAspectRatio="none" className={compact ? "mt-1 block h-6 w-full text-indigo-500 dark:text-indigo-400" : "mt-1 block h-7 w-full text-indigo-500 dark:text-indigo-400"} role="img" aria-label={`CPU use over time; dashed line at ${limit} ${unit}`}>
        <line x1={0} x2={100} y1={y(limit)} y2={y(limit)} className="stroke-red-400" strokeDasharray="4 3" vectorEffect="non-scaling-stroke" />
        <polyline points={points} fill="none" stroke="currentColor" strokeWidth={1.5} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
        <circle cx={98} cy={y(latest.cpu)} r={1.5} fill="currentColor" />
      </svg>
      {job.cpu_reading_reason && <Muted>{job.cpu_reading_reason}</Muted>}
    </div>
  );
}

function TlaStatus({ tla, duration, since, compact }: { tla: TlaDetail | undefined; duration: string; since: string; compact: boolean }) {
  const p = tla?.progress;
  const rate = tla && ratePerMinute(tla.levels);
  const e = p?.estimate;
  const durEl = (
    <span className="text-xs font-semibold tabular-nums text-zinc-900 dark:text-zinc-100 whitespace-nowrap" title={`since ${since}`}>
      {duration}
      {!compact && tla && <span className="ml-1 font-normal text-zinc-500">/ {dur(tla.cap_s)}</span>}
    </span>
  );
  if (!p) {
    return (
      <div className="flex items-baseline justify-between gap-2 tabular-nums">
        {dash}
        {durEl}
      </div>
    );
  }
  const etaNode = e?.state === "eta" ? (
    <>
      <span className="text-zinc-500">in </span>
      <span>{dur(Math.ceil(e.eta_ms / 1000))}</span>
      {e.confidence === "coarse" && <span className="ml-1"><Badge tone="warn">coarse</Badge></span>}
    </>
  ) : (
    <span>{tla?.estimate_note ?? e?.reason ?? "—"}</span>
  );
  if (compact) {
    return (
      <div className="min-w-28 text-right tabular-nums">
        <div className="flex items-baseline justify-between gap-2">
          <span className="text-xs font-medium text-zinc-900 dark:text-zinc-100 whitespace-nowrap">
            {count(p.distinct)}
            {rate != null && <span className="font-normal text-zinc-500"> · {count(Math.round(rate))}/m</span>}
          </span>
          {durEl}
        </div>
        <div className="mt-0.5 text-[11px] text-zinc-500 dark:text-zinc-400 whitespace-nowrap">
          {count(p.queue)} q · lvl {p.depth} · {etaNode}
        </div>
      </div>
    );
  }
  return (
    <div className="min-w-64 tabular-nums">
      <div className="flex items-baseline justify-between gap-3">
        <span className="text-sm font-medium text-zinc-900 dark:text-zinc-100 whitespace-nowrap">
          {count(p.distinct)}{" "}
          <span className="text-xs font-normal text-zinc-500 dark:text-zinc-400">
            distinct{rate != null && <> · {count(Math.round(rate))}/min</>}
          </span>
        </span>
        {durEl}
      </div>
      <div className="mt-1 flex items-baseline justify-between gap-3 text-xs text-zinc-500 dark:text-zinc-400 whitespace-nowrap">
        <span>{count(p.queue)} queued · lvl {p.depth}</span>
        <span>{etaNode}</span>
      </div>
    </div>
  );
}

function RunningRow({ job, onChanged }: { job: Job; onChanged: () => void }) {
  const tla = useModelDetail(job);
  const duration = dur(tla ? tla.running_s : job.elapsed_s);
  const since = clock(Date.now() - job.elapsed_s * 1000);
  return (
    <tr className="job-row cursor-pointer hover:bg-zinc-50/70 dark:hover:bg-zinc-800/30" data-job={job.id} onClick={() => navigate(`/jobs/${job.id}`)}>
      <Td>
        <JobCell
          job={job}
          wide
          truncateIdentity
          copyInTitle
          hideKindAndBranch
          leadingMeta={<HostBadge job={job} />}
          trailingMeta={<MemDiskStats job={job} inline />}
        />
      </Td>
      <Td className="w-80">
        {job.kind === "container"
          ? <CpuUsage job={job} duration={duration} since={since} compact={false} />
          : <TlaStatus tla={tla} duration={duration} since={since} compact={false} />}
      </Td>
      <Td className="w-14 text-right" onClick={(e) => e.stopPropagation()}>
        <JobControls compact job={job} onChanged={onChanged} />
      </Td>
    </tr>
  );
}

function MobileRunningRow({ job, onChanged }: { job: Job; onChanged: () => void }) {
  const tla = useModelDetail(job);
  const duration = dur(tla ? tla.running_s : job.elapsed_s);
  const since = clock(Date.now() - job.elapsed_s * 1000);
  return (
    <div
      className="job-row cursor-pointer border-b border-zinc-200 px-3.5 py-2.5 last:border-b-0 hover:bg-zinc-50/70 dark:border-zinc-800 dark:hover:bg-zinc-800/30"
      data-job={job.id}
      onClick={() => navigate(`/jobs/${job.id}`)}
    >
      <JobTitle job={job} truncateIdentity copyInTitle />
      <div className="mt-1.5 flex items-center justify-between gap-2.5">
        <div className="min-w-0 flex-1">
          <JobMeta
            job={job}
            copyInTitle
            hideKindAndBranch
            leadingMeta={<HostBadge job={job} />}
            className="mt-0"
          />
          <div className="mt-1"><MemDiskStats job={job} inline /></div>
        </div>
        <div className="flex shrink-0 items-center gap-2.5">
          {job.kind === "container"
            ? <CpuUsage job={job} duration={duration} since={since} compact />
            : <TlaStatus tla={tla} duration={duration} since={since} compact />}
          <div onClick={(e) => e.stopPropagation()}>
            <JobControls compact job={job} onChanged={onChanged} />
          </div>
        </div>
      </div>
    </div>
  );
}

/** What runs now. Never hidden: with nothing running it says so, in a card that keeps its height. */
export function Running({ jobs, onChanged }: { jobs: Job[]; onChanged: () => void }) {
  const showModel = jobs.some((job) => job.kind !== "container");
  const showCpu = jobs.some((job) => job.kind === "container");
  const narrow = usePhoneLayout();
  const progress = showModel ? (showCpu ? "CPU / States" : "States") : "CPU";
  const head = ["Job", progress, ""];
  return (
    <Card title="Running" count={jobs.length}>
      {narrow ? (
        jobs.length === 0 ? (
          <div className="px-4 py-8 text-center text-sm text-zinc-500">Nothing is running</div>
        ) : (
          <div className="running-phone">
            {jobs.map((job) => <MobileRunningRow key={job.id} job={job} onChanged={onChanged} />)}
          </div>
        )
      ) : (
        <Table head={head} className="phone-table running-phone">
          {jobs.length === 0 ? (
            <Empty columns={head.length}>Nothing is running</Empty>
          ) : (
            jobs.map((job) => <RunningRow key={job.id} job={job} onChanged={onChanged} />)
          )}
        </Table>
      )}
    </Card>
  );
}
