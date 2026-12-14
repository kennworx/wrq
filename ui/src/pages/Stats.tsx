import clsx from "clsx";
import { ArrowDown, ArrowUp } from "lucide-react";
import { useState, type ReactNode } from "react";
import { newestEnded, type Job, type RunnerUsageWindow, type StatsGauge, type StatsMetrics, type StatsOverview, type StatsTotals } from "../api/api";
import { useStatsQuery } from "../api/queries";
import { dur, gibs } from "../lib/format";
import { navigate, useSearch } from "../lib/router";
import { verdict, VERDICT_RULES } from "../lib/statsVerdict";
import { Card, Empty, Muted, Table, Td, inputClass, type Tone } from "../components/primitives";

const WINDOWS = [["1h", "last hour"], ["24h", "last 24 hours"], ["7d", "last 7 days"], ["all", "all time"]] as const;
const OUTCOMES = ["passed", "failed", "paused", "at_cap", "oom", "timeout", "unexpected", "cancelled", "error"];

type Row = Omit<StatsOverview, "kind" | "name" | "project" | "latest_job"> & { kind: string; name: string; project?: string | null; latest_job?: string; details?: string };
type Value = number | string | null;
type Column = {
  head: string;
  /** What the column sorts by; null sorts last in either direction. */
  value: (row: Row) => Value;
  cell: (row: Row) => ReactNode;
  /** Text columns sort ascending on the first click, numbers descending. */
  text?: boolean;
};

const toneText: Record<Tone, string> = {
  neutral: "text-zinc-500 dark:text-zinc-400",
  good: "text-emerald-700 dark:text-emerald-300",
  bad: "text-red-700 dark:text-red-300",
  warn: "text-amber-700 dark:text-amber-300",
  info: "text-sky-700 dark:text-sky-300",
  accent: "text-indigo-700 dark:text-indigo-300",
};

const NONE = <span className="text-zinc-400">—</span>;
const outcome = (key: string): Column["value"] => (row) => row.outcomes[key] ?? 0;
const memory = (gib: number | null) => gib == null ? NONE : gibs(gib);
const rowName = (row: Row) => `${row.kind} ${row.name} ${row.project ?? ""}`;

function StatsLink({ href, children }: { href: string; children: ReactNode }) {
  return <a href={href} className="font-medium underline underline-offset-2" onClick={(e) => {
    if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    navigate(href);
  }}>{children}</a>;
}

const columns = (first: string, firstValue: Column["value"]): Column[] => [
  {
    head: first,
    text: true,
    value: firstValue,
    cell: (row) =>
      row.latest_job == null ? (
        <span className="font-medium">{row.name}</span>
      ) : (
        <div className="min-w-28">
          <a
            href={`/jobs/${row.latest_job}`}
            title="Open its latest job"
            className="font-medium hover:underline"
            onClick={(e) => {
              e.preventDefault();
              navigate(`/jobs/${row.latest_job}`);
            }}
          >
            {row.name}
          </a>
          <Muted>{row.kind}</Muted>
        </div>
      ),
  },
  {
    head: "Verdict",
    text: true,
    value: (row) => verdict(row).text,
    cell: (row) => {
      const { text, tone } = verdict(row);
      return <span className={clsx("block min-w-44", toneText[tone])}>{text}</span>;
    },
  },
  { head: "Runs", value: (row) => row.runs, cell: (row) => row.runs },
  { head: "Pass", value: outcome("passed"), cell: (row) => row.outcomes.passed ?? 0 },
  { head: "Fail", value: outcome("failed"), cell: (row) => row.outcomes.failed ?? 0 },
  { head: "Pause", value: outcome("paused"), cell: (row) => row.outcomes.paused ?? 0 },
  { head: "At cap", value: outcome("at_cap"), cell: (row) => row.outcomes.at_cap ?? 0 },
  { head: "OOM", value: outcome("oom"), cell: (row) => row.outcomes.oom ?? 0 },
  { head: "Declared", value: (row) => row.declared_gib, cell: (row) => memory(row.declared_gib) },
  { head: "Peak max", value: (row) => row.peak_max_gib, cell: (row) => memory(row.peak_max_gib) },
  { head: "Peak median", value: (row) => row.peak_median_gib, cell: (row) => memory(row.peak_median_gib) },
  { head: "Peak p95", value: (row) => row.peak_p95_gib, cell: (row) => memory(row.peak_p95_gib) },
  { head: "Ratio", value: (row) => row.ratio, cell: (row) => (row.ratio == null ? NONE : `${row.ratio.toFixed(1)}×`) },
  {
    head: "CPUs",
    value: (row) => row.cpus,
    cell: (row) => (
      <>
        {row.cpus}
        <Muted>peak {row.peak_cpus_max.toFixed(1)}</Muted>
      </>
    ),
  },
  { head: "Run median", value: (row) => row.running_s.median, cell: (row) => dur(row.running_s.median) },
  { head: "Run p95", value: (row) => row.running_s.p95, cell: (row) => dur(row.running_s.p95) },
  {
    head: "Run max",
    value: (row) => row.running_s.max,
    cell: (row) => <span className={clsx(row.cap_s != null && row.running_s.max >= row.cap_s && toneText.warn)}>{dur(row.running_s.max)}</span>,
  },
  { head: "Cap", value: (row) => row.cap_s, cell: (row) => (row.cap_s == null ? NONE : dur(row.cap_s)) },
  { head: "Wait median", value: (row) => row.wait_s?.median ?? null, cell: (row) => (row.wait_s ? dur(row.wait_s.median) : NONE) },
  { head: "Wait p95", value: (row) => row.wait_s?.p95 ?? null, cell: (row) => (row.wait_s ? dur(row.wait_s.p95) : NONE) },
  { head: "Waste GiB·h", value: (row) => row.waste_gib_h, cell: (row) => row.waste_gib_h.toFixed(1) },
];

/** Sizes sort in the order the API sends them: small to big, containers last. */
const SIZE_ORDER = ["small", "medium", "big", "container"];
const NAME_COLUMNS = columns("Job", rowName);
const SIZE_COLUMNS = columns("Size", (row) => SIZE_ORDER.indexOf(row.name));
const namedColumn = (head: string) => NAME_COLUMNS.find((col) => col.head === head)!;
const shortVerdict = { good: "ok", info: "lower memory", bad: "needs memory", warn: "needs cap", neutral: null, accent: null };
const overviewVerdict = (row: Row) => row.kind === "container" ? shortVerdict[verdict(row).tone] : null;
const OVERVIEW_COLUMNS: Column[] = [
  {
    head: "Job", text: true, value: rowName,
    cell: (row) => <div className="min-w-24 [overflow-wrap:anywhere]">
      <StatsLink href={row.details!}>{row.name}</StatsLink>
      {row.project && <Muted>{row.project}</Muted>}
    </div>,
  },
  namedColumn("Runs"),
  {
    head: "Pass / Fail / Other", value: outcome("passed"),
    cell: (row) => {
      const pass = row.outcomes.passed ?? 0;
      const fail = row.outcomes.failed ?? 0;
      return `${pass} / ${fail} / ${row.runs - pass - fail}`;
    },
  },
  {
    head: "Memory (GiB)", value: (row) => row.declared_gib,
    cell: (row) => row.declared_gib == null ? NONE : <>
      {memory(row.declared_gib)}<Muted>peak {memory(row.peak_max_gib)}</Muted>
    </>,
  },
  ...["CPUs", "Run median", "Run p95", "Wait median"].map(namedColumn),
  {
    head: "Verdict", text: true, value: overviewVerdict,
    cell: (row) => {
      const label = overviewVerdict(row);
      return label == null ? NONE : <span className={toneText[verdict(row).tone]}>{label}</span>;
    },
  },
  namedColumn("Waste GiB·h"),
];
type Order = { column: number; descending: boolean };

/** `rows` by `order`; a missing value goes last either way and equal values keep the name order. */
function sorted(rows: Row[], cols: Column[], order: Order, byProject = false): Row[] {
  const { value } = cols[order.column]!;
  const byName = (a: Row, b: Row) => rowName(a).localeCompare(rowName(b));
  return [...rows].sort((a, b) => {
    if (byProject) {
      const [aProject, bProject] = [a.project ?? "", b.project ?? ""];
      // Locale-equivalent names can still belong to different projects.
      if (aProject !== bProject) return aProject.localeCompare(bProject) || (aProject < bProject ? -1 : 1);
    }
    const [x, y] = [value(a), value(b)];
    if (x == null || y == null) return x == null && y == null ? byName(a, b) : x == null ? 1 : -1;
    const by = typeof x === "string" ? x.localeCompare(String(y)) : x - Number(y);
    return (order.descending ? -by : by) || byName(a, b);
  });
}

const Select = ({ label, value, onChange, children }: { label: string; value: string; onChange: (value: string) => void; children: ReactNode }) => (
  <select aria-label={label} className={inputClass} value={value} onChange={(e) => onChange(e.target.value)}>
    {children}
  </select>
);

/** A table of rows, sortable by every column; with no `initial` order the rows stay as the API sent them until a column is chosen. */
function StatsTable({ title, cols, rows, initial, overview, children }: { title: string; cols: Column[]; rows: Row[]; initial: Order | null; overview?: boolean; children?: ReactNode }) {
  const [order, setOrder] = useState<Order | null>(initial);
  const shown = order ? sorted(rows, cols, order) : overview ? sorted(rows, cols, { column: cols.length - 1, descending: true }, true) : rows;
  const head = cols.map((column, at) => (
    <button
      key={column.head}
      type="button"
      title={`Sort by ${overview && column.head === "Pass / Fail / Other" ? "passes" : column.head}`}
      className={clsx("flex items-center gap-1 text-left font-semibold tracking-wider uppercase hover:text-zinc-900 dark:hover:text-white", at > (overview ? 0 : 1) && "ml-auto text-right")}
      onClick={() => setOrder((now) => ({ column: at, descending: now?.column === at ? !now.descending : !column.text }))}
    >
      {column.head}
      {order?.column === at && (order.descending ? <ArrowDown className="size-3 shrink-0" /> : <ArrowUp className="size-3 shrink-0" />)}
    </button>
  ));
  return (
    <Card title={title} count={rows.length}>
      {children}
      <Table compact head={head} sort={order ? { column: order.column, direction: order.descending ? "descending" : "ascending" } : undefined}>
        {shown.length === 0 ? (
          <Empty columns={cols.length}>No finished job matches</Empty>
        ) : (
          shown.map((row) => (
            <tr key={row.details ?? rowName(row)} className="hover:bg-zinc-50/70 dark:hover:bg-zinc-800/30">
              {cols.map((column, at) => (
                <td key={column.head} className={clsx("px-1.5 py-2.5 align-top text-xs", at > (overview ? 0 : 1) && "text-right whitespace-nowrap tabular-nums")}>
                  {column.cell(row)}
                </td>
              ))}
            </tr>
          ))
        )}
      </Table>
    </Card>
  );
}

const hours = (n: number) => n.toFixed(1);
const percent = (share: number) => `${Math.round(share * 100)}%`;

/** The host's totals over the window, as labelled figures. */
function Totals({ totals, window, metrics }: { totals: StatsTotals; window: string; metrics?: StatsMetrics | null }) {
  const figures: [string, string, string][] = [
    ["Memory reserved", hours(totals.reserved_gib_h), "GiB·h"],
    ["Memory used", metrics?.sampled_memory_gib_h == null ? "no data" : hours(metrics.sampled_memory_gib_h), "GiB·h"],
    ["Reserved memory never used", totals.unused_share == null ? "—" : percent(totals.unused_share), ""],
    ["Memory-bound", percent(totals.memory_bound), "of the time"],
    ["CPUs reserved", hours(totals.reserved_cpu_h), "CPU·h"],
    ["CPUs used", !metrics?.sample_hosts.length ? "no data" : hours(totals.used_cpu_h), "CPU·h"],
    ["CPUs idle", hours(totals.idle_cpu_h), "CPU·h"],
    ["CPU-bound", percent(totals.cpu_bound), "of the time"],
  ];
  return (
    <Card title="Host totals" actions={<span className="text-xs text-zinc-500 dark:text-zinc-400">{window}</span>}>
      <dl className="grid grid-cols-2 gap-px bg-zinc-200 sm:grid-cols-4 dark:bg-zinc-800">
        {figures.map(([label, value, unit]) => (
          <div key={label} className="bg-white px-4 py-3 dark:bg-zinc-900">
            <dt className="text-xs text-zinc-500 dark:text-zinc-400">{label}</dt>
            <dd className="text-lg font-medium tabular-nums">
              {value} <span className="text-xs font-normal text-zinc-500 dark:text-zinc-400">{unit}</span>
            </dd>
          </div>
        ))}
      </dl>
      <p className="border-t border-zinc-200 px-4 py-2 text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
        {totals.runs === 0
          ? "No run in the window has its use metered yet."
          : `${totals.runs} runs counted, over ${hours(totals.hours)} h of ${totals.cpus} CPUs.`}{" "}
        Memory-bound and CPU-bound are the shares of that time in which a job waited for memory, or for CPUs. Idle CPUs are those no job reserved. Used CPU·h and memory GiB·h come from samples; the other figures, including reserved memory never used, count each metered run whole by its end time, excluding running jobs, so over a short window the idle figure is rough. The totals do not follow the project, kind and outcome filters.
      </p>
    </Card>
  );
}

const since = (ms: number) => `since ${new Date(ms).toLocaleString()}`;
const gaugeText = (value: StatsGauge | null, scale = 1, suffix = "") => value == null ? "no data" : `${(value.mean / scale).toFixed(1)}${suffix} / ${(value.max / scale).toFixed(1)}${suffix}`;

/** Recorded host and pool gauges and counter changes, independent of the job filters. */
function Allocations({ metrics }: { metrics: StatsMetrics | null | undefined }) {
  const poolTotals = metrics?.pool_totals ?? [];
  const firstSample = metrics?.sample_hosts.reduce<number | null>((first, host) => first == null ? host.since_ms : Math.min(first, host.since_ms), null);
  return <Card title="Allocation figures">
    <p className="px-4 py-2 text-xs text-zinc-500 dark:text-zinc-400">Mean / max over the selected window; counters are changes in the window. {!metrics?.sample_hosts.length ? "Samples: no data in this window." : `Samples ${since(firstSample!)}.`} {!metrics?.sample_hosts.length ? "" : `Throttled: ${metrics.throttled_seconds == null ? "no data" : dur(metrics.throttled_seconds)} (all hosts).`}</p>
    {metrics?.host_totals.map((host) => <p key={host.host ?? "unknown"} className="px-4 text-xs text-zinc-500 dark:text-zinc-400">{host.host ?? "Unknown host"}: {hours(host.cpu_hours)} CPU·h, {hours(host.memory_gib_hours)} GiB·h, throttled {host.throttled_seconds == null ? "no data" : dur(host.throttled_seconds)}</p>)}
    {metrics?.sample_hosts.map((host) => <p key={host.host ?? "unknown"} className="px-4 text-xs text-zinc-500 dark:text-zinc-400">{host.host ?? "Unknown host"} samples {since(host.since_ms)}</p>)}
    <p className="px-4 pt-2 text-xs text-zinc-500 dark:text-zinc-400">{poolTotals.length ? "Per-pool samples. Samples without a pool are included only in host totals." : "Per-pool samples: no data in this window."}</p>
    {poolTotals.map((row) => <p key={JSON.stringify([row.host, row.pool])} className="px-4 text-xs text-zinc-500 dark:text-zinc-400">{row.host} · {row.pool}: {hours(row.cpu_hours)} CPU·h, {hours(row.memory_gib_hours)} GiB·h, throttled {row.throttled_seconds == null ? "no data" : dur(row.throttled_seconds)}; samples {since(row.since_ms)}</p>)}
    {!metrics?.allocations.length ? <p className="px-4 py-3 text-sm">No allocation data in this window.</p> : metrics.allocations.map((row) => {
      const figures = [
        ["CPU use", gaugeText(row.used_cpu_millis, 1000, " CPUs")],
        ["Memory use", gaugeText(row.used_memory, 1024 ** 3, " GiB")],
        ["Declared CPUs", gaugeText(row.declared_cpus)],
        ["Declared memory", gaugeText(row.declared_memory_mib, 1024, " GiB")],
        ["Overcommit ratio", gaugeText(row.ratio, 1, "×")],
        ["Waiting for CPUs", gaugeText(row.cpu_waiting)],
        ["Waiting for memory", gaugeText(row.memory_waiting)],
        ["Reclaims", String(row.reclaims)],
        ["Failed reclaims", row.failed_reclaims?.toString() ?? "—"],
        ["Overload freezes", String(row.freezes)],
        ["Frozen time", dur(row.frozen_usec / 1_000_000)],
      ];
      if (row.scope === "pool" && row.overbooked_ms != null && row.overbooked_admissions != null) {
        figures.push(["Time overbooked", dur(row.overbooked_ms / 1000)], ["Overbooked admissions", String(row.overbooked_admissions)]);
      }
      if (row.scope === "host" && row.brake_held_ms != null && row.brake_held_admissions != null) {
        figures.push(["Brake held", dur(row.brake_held_ms / 1000)], ["Admissions held by brake", String(row.brake_held_admissions)]);
      }
      return <div key={`${row.host}:${row.scope}`} className="border-t border-zinc-200 p-4 dark:border-zinc-800">
        <h3 className="text-sm font-semibold">{row.host} · {row.scope}</h3>
        <p className="text-xs text-zinc-500 dark:text-zinc-400">Allocation records {since(row.since_ms)}{row.scope === "host" && !metrics.host_totals.some((host) => host.host === row.host) ? "; samples: no data in this window" : ""}</p>
        <dl className="mt-2 grid grid-cols-2 gap-3 sm:grid-cols-4 lg:grid-cols-5">{figures.map(([label, value]) => <div key={label}><dt className="text-xs text-zinc-500 dark:text-zinc-400">{label}</dt><dd className="text-sm tabular-nums">{value}</dd></div>)}</dl>
      </div>;
    })}
  </Card>;
}

const NAME_HELP = `Memory is in GiB; times are minutes and seconds; Ratio is declared over the largest peak. ${VERDICT_RULES}`;

function RunnerUsage({ title, usage }: { title: string; usage: RunnerUsageWindow }) {
  const cpu = (ms: number) => `${(ms / 1000).toLocaleString(undefined, { maximumFractionDigits: 3 })} CPU·s`;
  const share = usage.process_cpu_ms === 0 ? "—" : `${(100 * usage.exited_cpu_ms / usage.process_cpu_ms).toFixed(1)}%`;
  return <section aria-label={title} className="min-w-0">
    <h3 className="font-semibold">{title}</h3>
    {usage.minutes === 0 ? <p>No sampled minutes.</p> : <>
      <p>Process: {cpu(usage.process_cpu_ms)} · {usage.minutes} sampled minutes</p>
      <p>Unattributed (exited): {cpu(usage.exited_cpu_ms)} · {share}</p>
      <Table head={["Thread group", "CPU time"]}>
        {usage.thread_groups.map(({ thread, cpu_ms }) => <tr key={thread}><Td>{thread}</Td><Td>{cpu(cpu_ms)}</Td></tr>)}
      </Table>
      {usage.top_paths.length ? <Table head={["Top endpoints", "Handler CPU time"]}>
        {usage.top_paths.map(({ path, cpu_us }) => <tr key={path}><Td><code className="break-all">{path}</code></Td><Td>{cpu(cpu_us / 1000)}</Td></tr>)}
      </Table> : <p>No endpoint figures.</p>}
    </>}
  </section>;
}

function JobStats({ row }: { row: Row }) {
  const figures = NAME_COLUMNS.slice(2).filter((col) => !["Pass", "Fail", "Pause", "At cap", "OOM"].includes(col.head));
  return <Card title={row.name} actions={row.latest_job && <StatsLink href={`/jobs/${row.latest_job}`}>Latest run</StatsLink>}>
    <div className="space-y-3 p-4 text-sm">
      <Muted>{row.project}</Muted>
      <p className={toneText[verdict(row).tone]}>{verdict(row).text}</p>
      <dl className="grid grid-cols-2 gap-3 sm:grid-cols-4">
        {figures.map((col) => <div key={col.head}><dt><Muted>{col.head}</Muted></dt><dd>{col.cell(row)}</dd></div>)}
        <div><dt><Muted>Wait max</Muted></dt><dd>{row.wait_s ? dur(row.wait_s.max) : NONE}</dd></div>
        {OUTCOMES.map((name) => <div key={name}><dt><Muted>{name}</Muted></dt><dd>{row.outcomes[name] ?? 0}</dd></div>)}
      </dl>
      <Muted>{NAME_HELP}</Muted>
    </div>
  </Card>;
}

const queryString = (filters: Record<string, string>, pathProject?: string) => new URLSearchParams(
  Object.entries(filters).flatMap(([key, value]) => key === "project" && pathProject !== undefined ? [[key, pathProject]] : value ? [[key, value]] : []),
).toString();
const modelPath = /^\/stats\/(tla|quint)(?:\/([^/]+))?\/?$/;

// Escape empty and dot segments before the browser normalizes the path. Double a literal leading ~.
const encodeSegment = (value: string) => (/^(?:\.{0,2}$|~)/.test(value) ? "~" : "") + encodeURIComponent(value);
const decodeSegment = (value: string) => decodeURIComponent(value.startsWith("~") ? value.slice(1) : value);

function modelGroup(path: string) {
  const match = path.match(modelPath);
  if (!match) return null;
  try {
    return { kind: match[1]!, project: match[2] === undefined ? undefined : decodeSegment(match[2]) };
  } catch {
    return null;
  }
}

function jobGroup(path: string) {
  const match = path.match(/^\/stats\/job\/([^/]+)\/([^/]+)\/?$/);
  if (!match) return null;
  try {
    return { project: decodeSegment(match[1]!), name: decodeSegment(match[2]!) };
  } catch {
    return null;
  }
}

/** Host totals and job groups, or the details for one group. */
export function Stats({ jobs, path = "/stats" }: { jobs: Job[] | undefined; path?: string }) {
  const params = new URLSearchParams(useSearch());
  const filters = { project: params.get("project") ?? "", kind: params.get("kind") ?? "", outcome: params.get("outcome") ?? "", window: params.get("window") ?? "all" };
  const overview = path === "/stats" || path === "/stats/";
  const model = modelGroup(path);
  const group = jobGroup(path);
  const filterSuffix = (selected: typeof filters) => {
    const query = queryString({ ...selected, window: selected.window === "all" ? "" : selected.window });
    return query ? `?${query}` : "";
  };
  const suffix = filterSuffix(filters);
  const back = <StatsLink href={`/stats${suffix}`}>Back to Stats overview</StatsLink>;
  const finished = (jobs ?? []).filter((job) => job.state === "ended" || job.state === "paused").length;
  const query = queryString({ ...filters, kind: model?.kind ?? (group ? "container" : filters.kind) }, model?.project ?? group?.project);
  const answer = useStatsQuery(path, query, suffix, finished, newestEnded(jobs), overview, jobs !== undefined && (overview || model != null || group != null));
  // The stats snapshot supplies choices across all jobs; retain the selection during a refresh.
  const choices = (seen: string[], chosen: string) => [...new Set([...seen, chosen].filter(Boolean))].sort();
  const projects = choices(answer.data?.stats.choices?.projects ?? (jobs ?? []).map((job) => job.source.project), filters.project);
  const kinds = choices(answer.data?.stats.choices?.kinds ?? (jobs ?? []).map((job) => job.kind), filters.kind);
  const set = (key: keyof typeof filters) => (value: string) => navigate(`/stats${filterSuffix({ ...filters, [key]: value })}`, { scroll: false });
  if (!overview && !model && !group) return <>{back}<p>Stats page not found.</p></>;
  if (answer.isError) return <>{!overview && back}<p>Could not load stats: {answer.error.message}</p></>;
  if (answer.isPending) return <>{!overview && back}<p>Loading…</p></>;
  const { stats, suffix: appliedSuffix } = answer.data;
  if (model) return <>
    {back}
    <StatsTable title={`${model.kind === "tla" ? "TLA" : "Quint"} job names`} cols={NAME_COLUMNS} rows={stats.names} initial={{ column: NAME_COLUMNS.length - 1, descending: true }}>
      <p className="px-4 py-2 text-xs text-zinc-500 dark:text-zinc-400">{model.project && <strong className="block">{model.project}</strong>}{NAME_HELP}</p>
    </StatsTable>
  </>;
  if (group) {
    const row = stats.overview?.find((row) => row.kind === "container" && row.project === group.project && row.name === group.name);
    return <>{back}{row?.name != null ? <JobStats row={{ ...row, name: row.name }} /> : <p>No finished job matches.</p>}</>;
  }
  const rows: Row[] = (stats.overview ?? []).map((row) => ({
    ...row,
    name: row.name ?? (row.kind === "tla" ? "TLA" : "Quint"),
    details: (row.kind === "container" ? `/stats/job/${encodeSegment(row.project)}/${encodeSegment(row.name)}` : `/stats/${row.kind}/${encodeSegment(row.project)}`) + appliedSuffix,
  }));
  const sizes: Row[] = stats.sizes.map((size) => ({ ...size, name: size.size, kind: size.size === "container" ? "container" : "model" }));
  const windowName = WINDOWS.find(([value]) => value === stats.window)?.[1] ?? stats.window;
  return (
    <>
      <div className="flex flex-wrap items-center gap-2">
        <Select label="Project" value={filters.project} onChange={set("project")}>
          <option value="">all projects</option>
          {projects.map((project) => (
            <option key={project}>{project}</option>
          ))}
        </Select>
        <Select label="Kind" value={filters.kind} onChange={set("kind")}>
          <option value="">all kinds</option>
          {kinds.map((kind) => (
            <option key={kind}>{kind}</option>
          ))}
        </Select>
        <Select label="Outcome" value={filters.outcome} onChange={set("outcome")}>
          <option value="">any outcome</option>
          {OUTCOMES.map((name) => (
            <option key={name}>{name}</option>
          ))}
        </Select>
        <Select label="Window" value={filters.window} onChange={set("window")}>
          {WINDOWS.map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </Select>
        <span className="text-xs text-zinc-500 dark:text-zinc-400">The window chooses the host totals too; project, kind and outcome choose the rows of the tables.</span>
      </div>
      <Totals totals={stats.totals} window={windowName} metrics={stats.metrics} />
      <Allocations metrics={stats.metrics} />
      {stats.runner_usage && <Card title="wrq itself">
        <div className="grid gap-4 p-4 lg:grid-cols-2">
          <RunnerUsage title="Last hour" usage={stats.runner_usage.hour} />
          <RunnerUsage title="Last day" usage={stats.runner_usage.day} />
        </div>
      </Card>}
      {!!stats.ci_by_forge?.length && <Card title="CI by forge">
        <Table head={["Forge", "Runs", "Pass / Fail / Other"]}>
          {stats.ci_by_forge.map(({ forge_name, runs, outcomes }) => {
            const pass = outcomes.passed ?? 0;
            const fail = outcomes.failed ?? 0;
            return <tr key={forge_name}><Td>{forge_name}</Td><Td>{runs}</Td><Td>{pass} / {fail} / {runs - pass - fail}</Td></tr>;
          })}
        </Table>
      </Card>}
      <StatsTable title="Job overview" cols={OVERVIEW_COLUMNS} rows={rows} initial={null} overview>
        <p className="border-b border-zinc-200 px-4 py-2 text-xs text-zinc-500 dark:border-zinc-800 dark:text-zinc-400">
          {stats.runs} finished runs. Grouped by project, then by waste. Choose a job to see details.
        </p>
      </StatsTable>
      <StatsTable title="Sizes" cols={SIZE_COLUMNS} rows={sizes} initial={null} />
    </>
  );
}
