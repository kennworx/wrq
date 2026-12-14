import { useEffect, useState } from "react";
import { ArrowLeft } from "lucide-react";
import { type JobDetail, type Sample, type Step } from "../api/api";
import { useJobDetailQuery } from "../api/queries";
import { cpuReadingNote, dur, usageContainers, writtenText } from "../lib/format";
import { JobControls } from "../components/JobControls";
import { JobCell } from "../components/JobCell";
import { LogViewer } from "../components/LogViewer";
import { BuildLog, imageBuildFailed } from "../components/BuildLog";
import { StateBadge } from "../components/Queue";
import { RateCard } from "../components/RateCharts";
import { Comparison } from "../components/Comparison";
import { ResourceFigures } from "../components/ResourceFigures";
import { UsageProfile } from "../components/UsageProfile";
import { TlaPanel } from "../components/TlaPanel";
import { navigate } from "../lib/router";
import { Badge, Card, Muted, stateTone } from "../components/primitives";

export function JobPage({ id }: { id: string }) {
  const [jumpTo, setJumpTo] = useState<{ line: number; serial: number; attempt: number; jobId: string } | null>(null);
  const q = useJobDetailQuery(id);
  const job = q.data;
  const live = job?.state === "running" || job?.state === "stopping" || job?.state === "frozen";
  const clockRuns = live && !job?.cleaning_up;
  const now = useNow(clockRuns);
  // Anchor the live clock to the coordinator's elapsed time at receipt, not its start timestamp:
  // the browser's clock can differ from the coordinator's. A job that is not live stands still.
  const attemptS = job ? job.elapsed_s + (clockRuns ? Math.max(0, now - q.dataUpdatedAt) / 1000 : 0) : 0;
  const lastSample = job?.series.at(-1);
  // Resource samples arrive at most once a second; allow for the two-second refresh and jitter.
  const liveCpu = job?.state === "running" && lastSample && attemptS >= lastSample.t && attemptS - lastSample.t <= 5 ? lastSample.cpu : undefined;
  return (
    <>
      <a
        href="/"
        className="inline-flex items-center gap-1 text-xs text-zinc-500 hover:text-zinc-900 dark:text-zinc-400 dark:hover:text-white"
        onClick={(e) => {
          e.preventDefault();
          navigate("/");
        }}
      >
        <ArrowLeft className="size-3" /> Queue
      </a>
      {q.isError && <div className="rounded-lg border border-red-200 bg-red-50 px-4 py-2.5 text-sm text-red-700 dark:border-red-500/30 dark:bg-red-500/10 dark:text-red-300">{q.error.message}</div>}
      {q.isPending && <div className="py-24 text-center text-sm text-zinc-500">Loading {id}…</div>}
      {job && (
        <>
          <Header job={job} attemptS={attemptS} />
          <JobControls key={job.id} job={job} onChanged={() => void q.refetch()} />
          <TlaPanel job={job} comparison={<Comparison job={job} />} />
          <div className={job.tla ? "grid gap-5" : "grid gap-5 lg:grid-cols-2"}>
            {job.tla ? <RateCard tla={job.tla} /> : <Steps steps={job.steps} attemptS={attemptS} onJump={(line) => setJumpTo({ line, serial: Date.now(), attempt: job.attempt_number, jobId: job.id })} />}
            <Resources job={job} />
          </div>
          <UsageProfile profile={job.cleaning_up && job.usage_profile ? { ...job.usage_profile, position: null } : job.usage_profile} unavailable={job.usage_profile_unavailable} declared={job.declared_cpus ?? job.cpus} admitted={job.admitted_cpus} liveCpu={liveCpu} />
          <ResourceFigures figures={job.resource_figures} unavailable={job.resource_figures_unavailable} />
          {(job.has_build_log || job.build_waiting || imageBuildFailed(job)) && <BuildLog key={`build:${job.id}`} id={job.id} live={job.state === "queued"} />}
          {Array.from({ length: job.attempt_number }, (_, i) => <EarlierLog key={`${job.id}:${i}`} job={job} number={i} />)}
          {job.attempt_number > 0 && <h2 className="text-sm font-semibold">Attempt {job.attempt_number + 1} · current log · started {job.attempt_started_ms == null ? "unknown" : new Date(job.attempt_started_ms).toLocaleString()} · duration {job.attempt_started_ms == null ? "unknown" : dur(attemptS)}</h2>}
          <LogViewer key={`${job.id}:${job.attempt_number}`} jobId={job.id} state={job.state} live={live} service={job.service} sidecars={job.sidecars} jumpTo={jumpTo?.jobId === job.id && jumpTo.attempt === job.attempt_number ? jumpTo : null} />
        </>
      )}
    </>
  );
}

function EarlierLog({ job, number }: { job: JobDetail; number: number }) {
  const [opened, setOpened] = useState(false);
  const row = job.attempts?.find((item) => item.attempt === number);
  return <details onToggle={(event) => { if (event.currentTarget.open) setOpened(true); }} className="rounded-xl border border-zinc-200 p-4 dark:border-zinc-800">
    <summary className="cursor-pointer font-semibold">Attempt {number + 1} · started {row?.started_at == null ? "unknown" : new Date(row.started_at).toLocaleString()} · duration {row == null ? "unknown" : dur(row.ran_s)}</summary>
    {opened && <LogViewer jobId={job.id} attempt={number + 1} live={false} state="ended" jumpTo={null} service={job.service} sidecars={job.sidecars} />}
  </details>;
}

/** The clock the page's running times read: now, in ms, once a second while `active` (one timer for the page). */
function useNow(active: boolean): number {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active]);
  return now;
}

function Header({ job, attemptS }: { job: JobDetail; attemptS: number }) {
  const rows = job.attempts ?? [];
  const current = rows.find((row) => row.attempt === job.attempt_number);
  const currentS = current?.ran_s ?? (job.state === "queued" ? 0 : job.attempt_started_ms == null ? null : attemptS);
  const prior = rows.filter((row) => row.attempt < job.attempt_number);
  const total = currentS != null && prior.length === job.attempt_number && prior.every((row, i) => row.attempt === i)
    ? dur(prior.reduce((sum, row) => sum + row.ran_s, currentS)) : "unknown";
  const timing = `attempt ${job.attempt_number + 1}, running ${currentS == null ? "unknown" : dur(currentS)} (total ${total})`;
  return (
    <section className="rounded-xl border border-zinc-200 bg-white p-4 shadow-xs dark:border-zinc-800 dark:bg-zinc-900">
      <div className="flex flex-wrap items-center gap-3">
        <h1 className="sr-only">{job.name} · {job.id}</h1>
        <div className="min-w-0 flex-1 text-lg"><JobCell job={job} wide /></div>
        <StateBadge job={job} />
        {job.freeze_ready && <Badge>freeze-ready</Badge>}
        {job.pause && <span className="text-xs text-zinc-500 dark:text-zinc-400">{job.pause.text}</span>}
        {job.waiting_for && <Muted>{job.waiting_for}</Muted>}
        {job.build_waiting && job.build_waiting !== job.waiting_for && <Muted>{job.build_waiting}</Muted>}
        {imageBuildFailed(job) ? <a className="min-w-0 break-words text-xs text-red-700 underline dark:text-red-300" href="#build-log">{job.note}</a>
          : job.note && <span className="text-xs text-zinc-500 dark:text-zinc-400">{job.note}</span>}
      </div>
      <dl className="mt-3 grid grid-cols-2 gap-x-6 gap-y-2 text-sm sm:grid-cols-4">
        <Fact label="Job id"><span className="font-mono text-xs">{job.id}</span></Fact>
        <Fact label="Host">{job.host}</Fact>
        {job.source.owner && <Fact label="Owner (unverified)"><span className="break-all">{job.source.owner}</span></Fact>}
        {job.forgejo && <Fact label="Forgejo actor"><span className="break-all">{job.forgejo.actor ?? "(unverified)"}</span></Fact>}
        {job.forgejo && <Fact label="Forgejo event"><span className="break-all">{job.forgejo.event ?? "(unknown)"}</span></Fact>}
        <Fact label="Priority">{job.priority}</Fact>
        <Fact label="Elapsed">{job.state === "queued" ? `waiting ${dur(job.queued_s_ago)}` : dur(job.elapsed_s)}</Fact>
        {job.attempt_number > 0 && <Fact label="Attempts">{timing}</Fact>}
        {Array.from({ length: job.attempt_number }, (_, i) => {
          const waited = rows.find((row) => row.attempt === i)?.waited_s;
          return <div key={i} className="col-span-full"><Fact label={`Wait after attempt ${i + 1}`}>{waited == null ? "unknown" : dur(waited)}</Fact></div>;
        })}
      </dl>
    </section>
  );
}

const Fact = ({ label, children }: { label: string; children: React.ReactNode }) => (
  <div>
    <dt className="text-[11px] font-semibold tracking-wider text-zinc-500 uppercase dark:text-zinc-400">{label}</dt>
    <dd className="mt-0.5">{children}</dd>
  </div>
);

/**
 * The steps as a timeline: indented by depth, a bar from start to end on a shared scale. A running step, a group
 * included, has run for `attemptS − started_s`, which stands in for its duration until it ends.
 */
function Steps({ steps, attemptS, onJump }: { steps: Step[]; attemptS: number; onJump: (line: number) => void }) {
  const lasted = (s: Step) => s.duration_s ?? (s.state === "running" ? Math.max(0, attemptS - s.started_s) : 0);
  const end = Math.max(1, ...steps.map((s) => s.started_s + lasted(s)));
  return (
    <Card title="Steps" count={steps.length}>
      {steps.length === 0 && <p className="px-4 py-3 text-sm text-zinc-500">No steps reported.</p>}
      <ol id="steps" className="divide-y divide-zinc-100 dark:divide-zinc-800">
        {steps.map((s, i) => (
          <li key={i} className="step grid grid-cols-[minmax(8rem,12rem)_1fr_4.5rem] items-center gap-3 px-4 py-2 text-sm">
            <button disabled={s.line == null} onClick={() => s.line != null && onJump(s.line)} className="truncate text-left text-indigo-600 hover:underline disabled:text-zinc-500 disabled:no-underline dark:text-indigo-400" style={{ paddingLeft: `${s.depth * 16}px` }}>
              {s.name}
            </button>
            <div className="relative h-2 rounded-full bg-zinc-100 dark:bg-zinc-800" title={`${s.state}: ${dur(s.started_s)} + ${dur(lasted(s))}`}>
              <div
                className={`absolute h-2 rounded-full ${s.state === "pending" ? "bg-zinc-300 dark:bg-zinc-600" : s.state === "running" ? "bg-sky-500" : s.state === "passed" ? "bg-emerald-500" : "bg-red-500"}`}
                style={{ left: `${(s.started_s / end) * 100}%`, width: `${Math.max(1, (lasted(s) / end) * 100)}%` }}
              />
            </div>
            <span className={`text-right text-xs tabular-nums ${s.state === "running" ? "text-sky-600 dark:text-sky-400" : "text-zinc-500 dark:text-zinc-400"}`} title={s.state}>
              {s.state === "pending" ? "–" : s.duration_s == null && s.state !== "running" ? s.state : dur(lasted(s))}
            </span>
          </li>
        ))}
      </ol>
    </Card>
  );
}

const LENT_PLACEMENT = {
  pending: "pending",
  unknown: "unknown",
  lent: "confirmed on lent TLA CPUs",
  tests: "confirmed on tests pool CPUs",
};

function Resources({ job }: { job: JobDetail }) {
  const last = job.series[job.series.length - 1];
  const liveCpu = !job.cleaning_up && (job.state === "running" || job.state === "stopping");
  const cpuNote = liveCpu ? cpuReadingNote(job.elapsed_s, last?.t, job.cpu_reading_reason) : job.cleaning_up ? "attempt ended" : "no reading";
  const workers = job.workers == null ? undefined : `workers ${job.workers} of ${job.cpus} CPUs`;
  const sampleLabel = job.cleaning_up ? " (last sample)" : "";
  return (
    <Card title="Resources">
      <div className="space-y-4 p-4">
        {last && (!liveCpu || !cpuNote)
          ? <Meter label={`CPU${sampleLabel}`} value={last.cpu} limit={job.cpus} unit="cores" series={job.series} pick={(s) => s.cpu} extra={workers} />
          : <div className="flex items-baseline gap-2 text-sm">
              <span className="font-medium">CPU</span>
              <Muted>{cpuNote}</Muted>
              {workers && <Muted className="ml-auto">{workers}</Muted>}
            </div>}
        {liveCpu && !cpuNote && job.cpu_reading_reason && <Muted>{job.cpu_reading_reason}</Muted>}
        {job.cleaning_up && !last
          ? <div className="flex items-baseline gap-2 text-sm"><span className="font-medium">Memory</span><Muted>attempt ended</Muted></div>
          : <Meter label={`Memory${sampleLabel}`} value={last?.mem_gib ?? 0} limit={job.mem_gib} unit="GiB" series={job.series} pick={(s) => s.mem_gib} extra={`peak ${job.peak_mem_gib.toFixed(1)} GiB`} />}
        {job.log_bytes != null && <p className="text-sm text-zinc-500 dark:text-zinc-400">engine log files at teardown {writtenText(job.log_bytes)}</p>}
        {(job.state === "ended" || job.state === "running" || job.state === "stopping" || job.state === "frozen") && <p className="text-sm text-zinc-500 dark:text-zinc-400">written {writtenText(job.written_bytes)}</p>}
        {job.pool_lent && job.live && <div className="text-sm text-zinc-500 dark:text-zinc-400">
          <p>CPU reservation: lent pool</p>
          <p>CPU placement: {LENT_PLACEMENT[job.lent_placement ?? "unknown"]}</p>
        </div>}
        {job.lent_move && <p className="text-sm text-zinc-500 dark:text-zinc-400">Lent pool moved at {new Date(job.lent_move.at_ms).toLocaleString()} to CPUs {job.lent_move.cpu_ids.join(", ")}</p>}
        {usageContainers(job.container_count) && <p className="text-sm text-zinc-500 dark:text-zinc-400">{usageContainers(job.container_count)}</p>}
        <ContainerResources series={job.series} limit={job.mem_gib} written={job.container_written_bytes} />
        {job.memory_note && <p id="memory-note" className="text-sm text-zinc-500 dark:text-zinc-400">Memory {job.memory_note}</p>}
        {job.cpu_rounding && <p id="cpu-rounding" className="text-sm text-zinc-500 dark:text-zinc-400">{job.cpu_rounding}</p>}
        {job.sidecars && job.sidecars.length > 0 && (
          <p id="quota-note" className="text-sm text-zinc-500 dark:text-zinc-400">
            One quota: {job.service} and its sidecars ({job.sidecars.join(", ")}) share these CPUs and this memory; the meters add them up.
          </p>
        )}
        {job.overload_frozen_ms != null && <p>frozen {dur(Math.floor(job.overload_frozen_ms / 1000))}</p>}
        {job.oom_reason && <p id="oom-reason" className="text-sm text-red-600 dark:text-red-400">{job.oom_reason}</p>}
        <div id="last-output" className="text-sm">
          <span className="text-zinc-500 dark:text-zinc-400">Last output </span>
          <Badge tone={stateTone(job.state, job.outcome) === "info" ? "good" : "neutral"}>
            {job.last_output_s_ago == null ? "none yet" : `${dur(job.last_output_s_ago)} ago`}
          </Badge>
        </div>
      </div>
    </Card>
  );
}

/** Written bytes and sampled memory under the same container name. Absent memory readings are gaps. */
function ContainerResources({ series, limit, written }: { series: Sample[]; limit: number; written?: Record<string, number> }) {
  const splits = series.map((sample) => Object.entries(sample.containers ?? {}));
  // Assign older service-keyed samples only when the newer samples agree on one runtime name.
  const aliases = new Map<string, string | null>();
  for (const sample of splits) {
    for (const [key, { container_name: name }] of sample) {
      if (name === undefined) continue;
      const seen = aliases.get(key);
      aliases.set(key, seen === undefined || seen === name ? name : null);
    }
  }
  const memorySeries = splits.map((sample) => new Map(sample
    .map(([key, memory]) => [memory.container_name ?? aliases.get(key) ?? key, memory] as const)));
  const names = new Set(memorySeries.flatMap((sample) => [...sample.keys()]));
  const writes = new Map(Object.entries(written ?? {}));
  if (!names.size && !writes.size) return null;
  const width = 400;
  const height = 56;
  const column = width / Math.max(1, series.length);
  return (
    <div className="space-y-2">
      {names.size > 0 && <p className="text-xs text-zinc-500 dark:text-zinc-400">By container: anonymous + file cache (GiB); missing readings are gaps. The quota meter excludes inactive file cache.</p>}
      {[...new Set([...names, ...writes.keys()])].sort().map((name) => {
        const bytes = writes.get(name);
        if (!names.has(name)) {
          return <p key={name} className="text-sm text-zinc-500 dark:text-zinc-400 break-all">{name}: written {writtenText(bytes)}</p>;
        }
        const readings = memorySeries.map((sample) => sample.get(name));
        const max = Math.max(limit, 0.001, ...readings.map((memory) => memory ? (memory.anon_mib + memory.file_mib) / 1024 : 0));
        const scale = (mib: number) => (mib / 1024 / max) * (height - 2);
        return <div key={name} role="group" aria-label={name}>
          <div className="flex flex-wrap justify-between gap-x-2 text-xs">
            <span className="break-all font-medium">{name}</span>
            {bytes !== undefined && <span className="text-zinc-500 dark:text-zinc-400">written {writtenText(bytes)}</span>}
            <span className="text-zinc-500">scale {max.toFixed(1)} GiB</span>
          </div>
          <svg viewBox={`0 0 ${width} ${height}`} preserveAspectRatio="none" className="h-14 w-full" role="img" aria-label={`${name}: anonymous and file cache memory over time`}>
            {series.map((sample, i) => {
              const memory = readings[i];
              if (!memory) return null;
              const anon = scale(memory.anon_mib);
              const file = scale(memory.file_mib);
              return <g key={i}><title>{`${sample.t}s: anonymous ${(memory.anon_mib / 1024).toFixed(2)} GiB, file cache ${(memory.file_mib / 1024).toFixed(2)} GiB`}</title><rect x={i * column} y={height - anon} width={column} height={anon} className="fill-indigo-500" /><rect x={i * column} y={height - anon - file} width={column} height={file} className="fill-sky-400" /></g>;
            })}
          </svg>
        </div>;
      })}
      {names.size > 0 && <p className="text-xs text-zinc-500 dark:text-zinc-400"><span className="text-indigo-500">■</span> Anonymous <span className="text-sky-400">■</span> File cache</p>}
    </div>
  );
}

/** A number against its limit, and the 120 samples as a hand-drawn SVG area with the limit as a dashed line. */
function Meter({ label, value, limit, unit, series, pick, extra }: { label: string; value: number; limit: number; unit: string; series: Sample[]; pick: (s: Sample) => number; extra?: string }) {
  const W = 400;
  const H = 56;
  const pts = series.map((s, i) => [(i / Math.max(1, series.length - 1)) * W, H - (pick(s) / limit) * (H - 4) - 2] as const);
  const line = pts.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
  return (
    <div>
      <div className="flex items-baseline gap-2 text-sm">
        <span className="font-medium">{label}</span>
        <span className="tabular-nums">
          {value.toFixed(1)} of {limit} {unit}
        </span>
        <span className="text-xs text-zinc-500 tabular-nums dark:text-zinc-400">{Math.round((value / limit) * 100)}%</span>
        {extra && <Muted className="ml-auto">{extra}</Muted>}
      </div>
      <svg viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" className="mt-1.5 h-14 w-full text-indigo-500 dark:text-indigo-400" role="img" aria-label={`${label} over time against its limit of ${limit} ${unit}`}>
        <line x1={0} x2={W} y1={2} y2={2} className="stroke-red-400" strokeDasharray="4 3" strokeWidth={1} vectorEffect="non-scaling-stroke" />
        <polygon points={`0,${H} ${line} ${W},${H}`} fill="currentColor" opacity={0.12} />
        <polyline points={line} fill="none" stroke="currentColor" strokeWidth={1.5} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
      </svg>
    </div>
  );
}
