import type { Disk, Host, ImageReport, Job, TestsPool } from "../api/api";
import { diskFigures } from "../lib/disk";
import { dur, usageContainers, writtenText } from "../lib/format";
import { shortVersion } from "../lib/version";
import { JobCell } from "../components/JobCell";
import { JobBadge } from "../components/jobIcons";
import { navigate } from "../lib/router";
import { currentHostWait } from "../lib/queueWait";
import { waitingCause } from "../lib/waiting";
import { useModelDetail } from "../components/Running";
import { Badge, Card, Muted, stateTone, stateWord, Table, Td } from "../components/primitives";

type Cpu = Host["cpus"][number];
/** One row of the allocation list: consecutive CPU ids that one job holds (or that are all free) in one affinity set. */
type Run = { first: number; last: number; job: string | null; borrowed: boolean; set: "tla" | "general" | null };

const range = (first: number, last: number) => (first === last ? String(first) : `${first}-${last}`);

/** The host's CPUs by id, cut into runs: ids that follow each other with the same job, borrowing and affinity set. The tests pool's CPUs make no run: it is one block of its own. */
function runs(host: Host): Run[] {
  const out: Run[] = [];
  const pool = new Set([...(host.tests_pool?.cpus ?? []), ...(host.lent_pool?.cpus ?? [])]);
  for (const cpu of [...host.cpus].filter((cpu) => !pool.has(cpu.id)).sort((a, b) => a.id - b.id)) {
    const set = host.tla_cpus.includes(cpu.id) ? "tla" : host.general_cpus.includes(cpu.id) ? "general" : null;
    const last = out[out.length - 1];
    if (last && last.last + 1 === cpu.id && last.job === cpu.job && last.borrowed === cpu.borrowed && last.set === set) last.last = cpu.id;
    else out.push({ first: cpu.id, last: cpu.id, job: cpu.job, borrowed: cpu.borrowed, set });
  }
  return out;
}

/** Ids as comma-separated ranges: `6-9, 16, 19-20`. */
function ranges(ids: number[]): string {
  const parts: string[] = [];
  for (let i = 0; i < ids.length; ) {
    let j = i;
    while (ids[j + 1] === ids[j]! + 1) j++;
    parts.push(range(ids[i]!, ids[j]!));
    i = j + 1;
  }
  return parts.join(", ");
}

/** Consecutive ranges of ids below the host's highest listed CPU that its config leaves out: the reserve, which no job is pinned to. */
function untouchableRuns(cpus: Cpu[]): { first: number; last: number }[] {
  const listed = new Set(cpus.map((cpu) => cpu.id));
  const top = Math.max(-1, ...listed);
  const out: { first: number; last: number }[] = [];
  for (let id = 0; id <= top; id++) {
    if (listed.has(id)) continue;
    const last = out[out.length - 1];
    if (last && last.last + 1 === id) last.last = id;
    else out.push({ first: id, last: id });
  }
  return out;
}

type CpuEntry =
  | { first: number; kind: "untouchable"; last: number }
  | { first: number; kind: "run"; run: Run }
  | { first: number; kind: "pool"; pool: TestsPool; lent: boolean };

/** All CPU rows and pool blocks in ascending CPU id order, including untouchable reserve CPUs. */
function cpuEntries(host: Host): CpuEntry[] {
  const entries: CpuEntry[] = [
    ...untouchableRuns(host.cpus).map(({ first, last }) => ({ first, last, kind: "untouchable" as const })),
    ...runs(host).map((run) => ({ first: run.first, kind: "run" as const, run })),
  ];
  if (host.tests_pool) {
    const first = host.tests_pool.cpus.length ? Math.min(...host.tests_pool.cpus) : Number.MAX_SAFE_INTEGER;
    entries.push({ first, kind: "pool", pool: host.tests_pool, lent: false });
  }
  if (host.lent_pool) {
    const first = host.lent_pool.cpus.length ? Math.min(...host.lent_pool.cpus) : Number.MAX_SAFE_INTEGER;
    entries.push({ first, kind: "pool", pool: host.lent_pool, lent: true });
  }
  return entries.sort((a, b) => a.first - b.first);
}

const gib = (bytes: number) => (bytes / 2 ** 30).toFixed(1);

const SECTION_LABEL = "text-[11px] font-semibold tracking-wider text-zinc-500 uppercase dark:text-zinc-400";
const METRIC_VALUE = "text-xs tabular-nums text-zinc-800 dark:text-zinc-200";
const METRIC_SUB = "text-xs tabular-nums text-zinc-500 dark:text-zinc-400";

/** Last reported image sweep, without an engine request. */
function HostImages({ report }: { report: ImageReport }) {
  const kept = Object.entries(report.kept);
  return (
    <div className="space-y-1">
      <div className={SECTION_LABEL}>Images</div>
      <div className={METRIC_VALUE} title="Estimate: shared layers may count more than once">
        {report.count} ({report.wrq_count} wrq-produced), {gib(report.total_bytes)} GiB estimated
      </div>
      <div className={`flex flex-wrap items-center gap-x-2 gap-y-0.5 ${METRIC_SUB}`}>
        <span>Last sweep: {new Date(report.sweep_ms).toLocaleString()}, removed {report.removed}</span>
        {report.dangling != null && <span>{report.dangling} dangling</span>}
        {report.warn && <Badge tone="warn">image count exceeds {report.count_warn}{report.no_progress_passes != null && `; no removals in ${report.no_progress_passes} consecutive sweeps`}</Badge>}
        {report.sweep_error && <span className="text-red-600 dark:text-red-400">{report.sweep_error}</span>}
      </div>
      {kept.length > 0 && (
        <details className={METRIC_SUB}>
          <summary className="cursor-pointer hover:text-zinc-700 dark:hover:text-zinc-300">
            Kept breakdown ({kept.length})
          </summary>
          <ul className="mt-1 space-y-0.5 pl-3">
            {kept.map(([reason, count]) => <li key={reason}>kept {count}: {reason}</li>)}
          </ul>
        </details>
      )}
    </div>
  );
}

function DiskFree({ disk }: { disk: Disk }) {
  const tone = disk.short
    ? "text-red-600 dark:text-red-400"
    : disk.floor_bytes > 0 && disk.free_bytes < 1.5 * disk.floor_bytes
      ? "text-amber-700 dark:text-amber-400"
      : "text-zinc-800 dark:text-zinc-200";
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      <span className={`text-xs tabular-nums ${tone}`} title={`${disk.filesystem}: ${diskFigures(disk)}`}>{diskFigures(disk)}</span>
      {disk.short && <Badge tone="warn">below the {gib(disk.floor_bytes)} GiB floor: no new jobs</Badge>}
    </div>
  );
}

type CpuSet = "tla" | "general";
/** The affinity set a job is at home in (`JobKind::side`): container jobs in the general one, every model-checking kind in the TLA one. */
const homeSet = (job: Job): CpuSet => (job.kind === "container" ? "general" : "tla");
const cpuWord = (n: number) => (n === 1 ? "CPU" : "CPUs");
const setCpus = (host: Host, set: CpuSet) => (set === "tla" ? host.tla_cpus : host.general_cpus);
/** How many of a set's CPUs are free (`free`) or held by a job. */
const countIn = (host: Host, set: CpuSet, free: boolean) => host.cpus.filter((cpu) => setCpus(host, set).includes(cpu.id) && (cpu.job === null && !host.lent_pool?.cpus.includes(cpu.id)) === free).length;
/** A free row's text: the free CPUs of its set and the host's free memory, nothing else. */
const free = (host: Host, set: CpuSet | null) => {
  const cpus = set ? countIn(host, set, true) : host.cpus.filter((cpu) => cpu.job === null).length;
  return ` · ${cpus} ${cpuWord(cpus)}${set ? ` of ${set}` : ""} · ${(host.free_memory_mib / 1024).toFixed(1)} GiB memory`;
};
const NEUTRAL = "text-xs text-zinc-600 dark:text-zinc-300";

/** The cell of a job: the main page's own, or just its id when the page has no record of the job. */
function Who({ id, job, split, borrowed }: { id: string; job: Job | undefined; split?: string; borrowed?: string }) {
  if (job) return <><JobCell job={job} split={split} borrowed={borrowed} />{job.freeze_ready && <Badge>freeze-ready</Badge>}</>;
  return <div className="flex items-center gap-1.5"><a href={`/jobs/${id}`} title={id} className="font-mono text-xs text-zinc-500 hover:underline dark:text-zinc-400" onClick={(e) => e.preventDefault()}>{id.slice(0, 12)}</a>{split && <JobBadge name="split" label={split} tone="warn" />}{borrowed && <JobBadge name="lent" label={borrowed} tone="warn" />}</div>;
}

/** A job's CPU ids on the host, ascending, and the rows (runs) they fill. */
type Held = { ids: number[]; rows: number };

/** What each job holds on the host: its ids in order and how many rows of the list they fill. */
function holdings(host: Host): Map<string, Held> {
  const held = new Map<string, Held>();
  for (const cpu of [...host.cpus].sort((a, b) => a.id - b.id)) {
    if (!cpu.job) continue;
    if (!held.has(cpu.job)) held.set(cpu.job, { ids: [], rows: 0 });
    held.get(cpu.job)!.ids.push(cpu.id);
  }
  for (const run of runs(host)) if (run.job) held.get(run.job)!.rows++;
  return held;
}

/** What a running job holds, beside its cell: its CPUs and its memory. A job on several rows says what this row holds ("4 CPUs here"); its first row adds the whole job. */
function Holds({ job, here, held, first }: { job: Job; here: number; held: Held; first: boolean }) {
  if (held.rows < 2) {
    return (
      <div className={`${NEUTRAL} whitespace-nowrap tabular-nums`}>
        <div>{job.cpus} {cpuWord(job.cpus)}</div>
        <div>{job.mem_gib.toFixed(1)} GiB</div>
        {usageContainers(job.container_count) && <div>{usageContainers(job.container_count)}</div>}
      </div>
    );
  }
  return (
    <div className={`${NEUTRAL} tabular-nums`}>
      <div className="whitespace-nowrap">{here} {cpuWord(here)} here</div>
      {first && <Muted>of {job.cpus} {cpuWord(job.cpus)} {job.mem_gib.toFixed(1)} GiB, ids {ranges(held.ids).replaceAll("-", "–")}</Muted>}
      {first && usageContainers(job.container_count) && <div>{usageContainers(job.container_count)}</div>}
    </div>
  );
}

/** A pool job's CPU quota and memory. */
function PoolHolds({ job, cpus }: { job: Job; cpus: number }) {
  return (
    <div className={`${NEUTRAL} whitespace-nowrap tabular-nums`}>
      <div>limit {cpus} {cpuWord(cpus)}</div>
      <div>{job.mem_gib.toFixed(1)} GiB</div>
      {usageContainers(job.container_count) && <div>{usageContainers(job.container_count)}</div>}
    </div>
  );
}

/** One block per pool with declared CPUs, followed by a row for each job in it. */
function PoolRows({ pool, byId, lent = false }: { pool: TestsPool; byId: Map<string, Job>; lent?: boolean }) {
  const span = ranges(pool.cpus).replaceAll("-", "–");
  return (
    <>
      <tr className="pool-block">
        <Td className="font-mono tabular-nums">{ranges(pool.cpus)}</Td>
        <Td>
          <Badge>{lent ? "tla" : "general"}</Badge>
        </Td>
        <Td>
          <span className={NEUTRAL}>{lent ? "lent pool" : "tests pool"} {span}: {pool.used} of {pool.size} CPUs declared{!lent && ` · ${Math.max(0, pool.used - pool.size)} overbooked`}</span>
          <span className={`block ${NEUTRAL}`} title="When load-aware admission is on, overbooking uses measured pool load and the incoming job’s expected CPU use, with reservations for startup. Settled jobs do not reserve past peaks.">{pool.load
            ? `load ${pool.load.avg10.toFixed(0)}% (10 s) · ${pool.load.avg60.toFixed(0)}% (60 s) · busiest ${pool.load.max_cpu_avg10.toFixed(0)}% (10 s)`
            : "load unknown"}</span>
        </Td>
        <Td />
        <Td />
        <Td />
      </tr>
      {pool.jobs.map(({ id, cpus }) => {
        const job = byId.get(id);
        return (
          <tr key={id} className={`pool-job ${CLICKABLE}`} onClick={() => navigate(`/jobs/${id}`)}>
            <Td />
            <Td />
            <Td>
              <Who id={id} job={job} borrowed={lent ? "lent pool" : undefined} />
              {lent && <span className={NEUTRAL}>lent pool</span>}
              {lent && job?.forgejo?.workflow_id && <div className={`${NEUTRAL} max-w-72 break-all`}>Workflow: {job.forgejo.workflow_id}</div>}
            </Td>
            <Td>{job && <PoolHolds job={job} cpus={cpus} />}</Td>
            <Td>{job && <Phase job={job} />}</Td>
            <Td className="whitespace-nowrap tabular-nums">{job && <Time job={job} />}</Td>
          </tr>
        );
      })}
    </>
  );
}

const CLICKABLE = "cursor-pointer hover:bg-zinc-50/70 dark:hover:bg-zinc-800/30";

/** A running job's time: what counts against its cap over the cap (red from nine tenths of it), or the elapsed time of a job with no cap. */
function Time({ job }: { job: Job }) {
  const tla = useModelDetail(job);
  const spent = tla ? tla.running_s : job.elapsed_s;
  const near = tla && tla.cap_s > 0 && spent >= tla.cap_s * 0.9;
  return <span className={near ? "text-red-600 dark:text-red-400" : undefined}>{dur(spent)}{tla && ` / ${dur(tla.cap_s)}`}</span>;
}

/** A job's phase when it is not simply running; a stopping job shows how long it has been stopping, in the warning colour past a minute. */
function Phase({ job }: { job: Job }) {
  const word = stateWord(job);
  if (word === "running") return null;
  const stopping = job.state === "stopping" ? job.stopping_s : null;
  return (
    <div className="flex items-baseline gap-2">
      <Badge tone={stateTone(job.state, job.outcome)}>{word}</Badge>
      {stopping != null && <span className={stopping >= 60 ? "text-amber-700 dark:text-amber-400" : "text-zinc-500 dark:text-zinc-400"}>{dur(stopping)}</span>}
    </div>
  );
}

/** What a waiting job lacks, in words: the ledger's keyword with the job's ask and the host's state beside it. */
function reasonText(reason: string | null, job: Job | undefined, host: Host): string {
  const kind = reason?.trim().toLowerCase();
  if (!kind) return "no reason reported";
  if (kind === "hold") return "held by the owner";
  if (kind === "admission") return "next in line, being admitted";
  if (kind === "memory") return job ? `${job.mem_gib.toFixed(1)} GiB of memory (${(host.free_memory_mib / 1024).toFixed(1)} GiB free)` : "not enough free memory";
  if (kind === "general cpus") return `waiting for ${reason!.trim()}`;
  if (kind === "cpus") {
    if (!job) return "not enough free CPUs";
    const set = homeSet(job);
    return `${job.cpus} CPUs of ${set} (${countIn(host, set, false)} of ${setCpus(host, set).length} held)`;
  }
  return reason!.trim();
}

/** Problem badges shown in a host's card header; healthy hosts stay uncluttered. */
function hostAlerts(host: Host, queueHeld?: boolean) {
  const badges: React.ReactNode[] = [];
  if (host.state === "down" || (host.available === false && host.state !== "silent")) {
    badges.push(<Badge key="contact" tone="bad" dot>Down</Badge>);
  } else if (host.state === "silent") {
    badges.push(<Badge key="contact" tone="warn" dot>Silent</Badge>);
  }
  if (host.disk?.some((d) => d.short)) {
    badges.push(<Badge key="disk" tone="bad" dot>Disk low</Badge>);
  }
  if (host.disk_writes?.level === "warn") {
    badges.push(<Badge key="writes" tone="warn" dot>High disk writes</Badge>);
  }
  if (host.image_report?.sweep_error) {
    badges.push(<Badge key="images" tone="bad" dot>Image sweep failed</Badge>);
  } else if (host.image_report?.warn) {
    badges.push(<Badge key="images" tone="warn" dot>High image count</Badge>);
  }
  if (queueHeld) {
    badges.push(<Badge key="hold" tone="warn">queue held: no new jobs</Badge>);
  }
  return badges.length ? <div className="flex flex-wrap items-center gap-1.5">{badges}</div> : undefined;
}

/** The hosts' ledgers: each CPU run in id order with the job holding it, and the jobs waiting. */
export function Hosts({ hosts, jobs, queueHeld, usage, version }: { hosts: Host[]; jobs?: Job[] | undefined; queueHeld?: boolean; usage?: string | null | undefined; version?: string | undefined }) {
  const byId = new Map((jobs ?? []).map((job) => [job.id, job]));
  return (
    <div className="space-y-5">
      <h1 className="text-xl font-semibold">Hosts and ledger</h1>
      {hosts.map((host) => {
        const size = host.state_volume;
        const held = holdings(host);
        const shown = new Set<string>();
        return (
          <Card key={host.host} title={host.host} actions={hostAlerts(host, queueHeld)}>
            {Object.entries(host.forge_status ?? {}).map(([name, status]) => (
              <Muted key={name} className="break-words px-4 py-2">{name} — {status}</Muted>
            ))}
            <Table className="phone-table host-cpus-phone" head={["CPUs", "Set", "Job", "Holds", "Phase", "Time"]}>
              {cpuEntries(host).map((entry) => {
                if (entry.kind === "untouchable") {
                  return (
                    <tr key={`untouchable-${entry.first}`} className="cpu-reserve">
                      <Td className="font-mono tabular-nums">{range(entry.first, entry.last)}</Td>
                      <Td><Badge>reserve</Badge></Td>
                      <Td><span className={NEUTRAL}>untouchable</span></Td>
                      <Td />
                      <Td />
                      <Td />
                    </tr>
                  );
                }
                if (entry.kind === "pool") {
                  return <PoolRows key={entry.lent ? "lent-pool" : "tests-pool"} pool={entry.pool} byId={byId} lent={entry.lent} />;
                }
                const { run } = entry;
                const job = run.job ? byId.get(run.job) : undefined;
                const id = run.job;
                const mine = id ? held.get(id)! : undefined;
                const first = !!id && !shown.has(id);
                if (id) shown.add(id);
                const pieces = mine ? ranges(mine.ids).split(", ") : [];
                const split = pieces.length > 1 ? `split over ${pieces.length} pieces: ids ${pieces.join(", ")}` : undefined;
                const borrowed = run.borrowed ? `borrowed from ${run.set === "tla" ? "tla" : "general"}` : undefined;
                return (
                  <tr key={run.first} className={id ? `cpu-run ${CLICKABLE}` : "cpu-run"} onClick={id ? () => navigate(`/jobs/${id}`) : undefined}>
                    <Td className="font-mono tabular-nums">{range(run.first, run.last)}</Td>
                    <Td>{run.set && <Badge>{run.set}</Badge>}</Td>
                    <Td>
                      {id ? (
                        <Who id={id} job={job} split={split} borrowed={borrowed} />
                      ) : (
                        <span className={NEUTRAL}>free{free(host, run.set)}</span>
                      )}
                    </Td>
                    <Td>{job && mine && <Holds job={job} here={run.last - run.first + 1} held={mine} first={first} />}</Td>
                    <Td>{job && <Phase job={job} />}</Td>
                    <Td className="whitespace-nowrap tabular-nums">{job && <Time job={job} />}</Td>
                  </tr>
                );
              })}
            </Table>
            <div className="grid gap-4 border-t border-zinc-200 bg-zinc-50/40 px-4 py-3.5 sm:grid-cols-2 lg:grid-cols-3 dark:border-zinc-800 dark:bg-zinc-900/30">
              <div className="space-y-1">
                <div className={SECTION_LABEL}>Memory</div>
                <div className={METRIC_VALUE}>
                  {(host.free_memory_mib / 1024).toFixed(1)} GiB free{host.log_reserve_mib === undefined ? "" : ` · logs ${host.log_reserve_mib} MiB of the reserve`}
                </div>
              </div>
              <div className="space-y-1">
                <div className={SECTION_LABEL}>CPU pressure</div>
                <div className={host.cpu_pressure ? METRIC_VALUE : METRIC_SUB}>
                  {host.cpu_pressure
                    ? `stalled ${host.cpu_pressure.avg10.toFixed(1)}% (10s) / ${host.cpu_pressure.avg60.toFixed(1)}% (60s) · load ${host.cpu_pressure.load1_per_cpu.toFixed(2)} per CPU`
                    : "no data"}
                </div>
              </div>
              <div className="space-y-1">
                <div className={SECTION_LABEL}>Disk space</div>
                {host.disk?.length ? (
                  <div className="space-y-1">
                    {host.disk.map((disk) => <DiskFree key={disk.filesystem} disk={disk} />)}
                  </div>
                ) : (
                  <div className={METRIC_SUB}>not reported</div>
                )}
              </div>
              <div className="space-y-1">
                <div className={SECTION_LABEL}>Disk writes</div>
                <div className="flex flex-wrap items-center gap-1.5">
                  <span className={host.disk_writes ? METRIC_VALUE : METRIC_SUB}>
                    {host.disk_writes ? host.disk_writes.text.replace(/^disk\s+/i, "") : "not configured"}
                  </span>
                  {host.disk_writes?.level === "warn" && <Badge tone="warn">ALERT</Badge>}
                </div>
              </div>
              <div className="space-y-1">
                <div className={SECTION_LABEL}>State volume{size?.partial && " · partial"}</div>
                {size ? (
                  <div className={`flex flex-wrap gap-x-3 gap-y-0.5 ${METRIC_VALUE}`}>
                    {(["database", "backups", "attempts", "archives", "samples"] as const).map((kind) => {
                      const status = size.incomplete?.[kind];
                      const figure = status === "unknown" ? "unknown" : writtenText(size[`${kind}_bytes`]);
                      return <span key={kind}>{kind} {figure}{status === "partial" && " (partial)"}</span>;
                    })}
                  </div>
                ) : (
                  <div className={METRIC_SUB}>unknown</div>
                )}
              </div>
              {host.image_report && <HostImages report={host.image_report} />}
            </div>
            {host.waiting.length > 0 && (
              <>
                <h3 className="border-t border-zinc-200 px-4 py-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase dark:border-zinc-800 dark:text-zinc-400">Waiting</h3>
                <Table className="phone-table" head={["Job", "Waiting for"]}>
                  {host.waiting.map((record) => {
                    const wait = currentHostWait(record, host.snapshot, byId);
                    const queued = byId.get(wait.id);
                    const fallback = reasonText(wait.waiting_for, queued, host);
                    const short = wait.short || wait.why;
                    const label = short ? waitingCause(wait.waiting_for, short, fallback) : fallback;
                    const title = short ? waitingCause(wait.waiting_for, wait.why || short, fallback) : undefined;
                    return (
                      <tr key={wait.id} className={CLICKABLE} onClick={() => navigate(`/jobs/${wait.id}`)}>
                        <Td>
                          <Who id={wait.id} job={queued} />
                        </Td>
                        <Td>
                          <div className="max-w-96 truncate" title={title}>{label}</div>
                          {queued && <Muted>waited {dur(queued.queued_s_ago)}</Muted>}
                        </Td>
                      </tr>
                    );
                  })}
                </Table>
              </>
            )}
          </Card>
        );
      })}
      {version && <Muted>Runner <span title={version}>{shortVersion(version)}</span></Muted>}
      {usage && <Muted>{usage}</Muted>}
    </div>
  );
}
