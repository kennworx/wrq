// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "../src/App";
import { Stats } from "../src/pages/Stats";
import { api, type Job, type Stats as StatsAnswer, type StatsName, type StatsOverview, type StatsSize, type StatsTotals } from "../src/api/api";
import { verdict } from "../src/lib/statsVerdict";

const row = (over: Partial<StatsName>): StatsName => ({
  kind: "container", name: "gate", latest_job: "gate-last", runs: 5, outcomes: { passed: 5 },
  declared_gib: 8, peak_max_gib: 1.3, peak_median_gib: 1, peak_p95_gib: 1.25, ratio: 8 / 1.3, cpus: 2, peak_cpus_max: 1.5,
  running_s: { median: 600, p95: 900, max: 1000 }, cap_s: null, wait_s: { median: 30, p95: 125, max: 200 }, waste_gib_h: 1.1, ...over,
});

// The fixed history: the API's order (not the page's), so the page's own default order is seen.
const OOM = row({ kind: "quint", name: "lease", latest_job: "lease-last", runs: 5, outcomes: { passed: 1, oom: 4 }, declared_gib: 2, peak_max_gib: 2, peak_median_gib: 2, peak_p95_gib: 2, ratio: 1, cpus: 1, waste_gib_h: 0, wait_s: { median: 400, p95: 900, max: 900 } });
const FITS = row({ name: "lint", latest_job: "lint-last", runs: 12, outcomes: { passed: 11, failed: 1 }, declared_gib: 1, peak_max_gib: 0.6, peak_median_gib: 0.5, peak_p95_gib: 0.6, ratio: 1 / 0.6, waste_gib_h: 0.1 });
const CAPPED = row({ kind: "tla", name: "model", latest_job: "model-last", runs: 3, outcomes: { at_cap: 3 }, declared_gib: 4, peak_max_gib: 3.5, peak_median_gib: 3.4, peak_p95_gib: 3.5, ratio: 4 / 3.5, running_s: { median: 300, p95: 300, max: 301 }, cap_s: 300, wait_s: null, waste_gib_h: 0.04 });
const WASTES = row({});
const TOTALS: StatsTotals = {
  runs: 20, reserved_gib_h: 12.34, used_gib_h: 2.5, unused_share: 0.797, reserved_cpu_h: 3.04, used_cpu_h: 1.25, idle_cpu_h: 13, cpus: 8, hours: 2, memory_bound: 0.123, cpu_bound: 0.03,
};
const size = (name: string, over: Partial<StatsSize> = {}): StatsSize => {
  const { kind: _kind, name: _name, latest_job: _latest, ...numbers } = row({});
  return { size: name, ...numbers, ...over };
};
// Sizes come small to big with containers last; the API's order is kept until a column is chosen.
const SIZES = [size("small", { runs: 7, outcomes: { passed: 3, oom: 4 }, declared_gib: 2, peak_max_gib: 2, ratio: 1, cap_s: 300 }), size("big", { runs: 2 }), size("container", { runs: 9 })];
const OVERVIEW: StatsOverview[] = [
  { ...OOM, kind: "quint", name: null, project: "org/wrq", declared_gib: null, peak_max_gib: null, peak_median_gib: null, peak_p95_gib: null, ratio: null },
  { ...CAPPED, kind: "tla", name: null, project: "org/wrq", declared_gib: null, peak_max_gib: null, peak_median_gib: null, peak_p95_gib: null, ratio: null },
  { ...WASTES, kind: "container", project: "org/wrq", name: "gate / lint" },
  { ...WASTES, kind: "container", project: "other", name: "gate / lint", latest_job: "other-last", waste_gib_h: 0.2 },
  { ...FITS, kind: "container", project: "org/wrq" },
];
const ANSWER: StatsAnswer = { window: "all", runs: 25, names: [OOM, FITS, CAPPED, WASTES], overview: OVERVIEW, sizes: SIZES, totals: TOTALS, metrics: { samples_since: "1970-01-01T00:00:01.000Z", sample_hosts: [{ host: "host", since: "1970-01-01T00:00:01.000Z" }], allocations_since: null, throttled_seconds: 0, sampled_memory_gib_h: null, host_totals: [], allocations: [] } };

test("wrq itself shows CPU, unattributed share and top endpoints for both windows", async () => {
  const hour = { minutes: 60, process_cpu_ms: 4000, exited_cpu_ms: 1000, thread_groups: [{ thread: "tick", cpu_ms: 3000 }], top_paths: [{ path: "/api/v1/jobs/{id}", cpu_us: 530000 }] };
  const day = { ...hour, minutes: 820, process_cpu_ms: 65500, exited_cpu_ms: 0 };
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, runner_usage: { hour, day } } as StatsAnswer);
  render(page());
  const section = await screen.findByRole("region", { name: "wrq itself" });
  const lastHour = within(section).getByRole("region", { name: "Last hour" });
  expect(lastHour.textContent).toContain("25.0%");
  expect(lastHour.textContent).toContain("tick");
  expect(lastHour.textContent).toContain("/api/v1/jobs/{id}");
  const lastDay = within(section).getByRole("region", { name: "Last day" });
  expect(lastDay.textContent).toContain("65.5 CPU·s");
  expect(lastDay.textContent).toContain("820 sampled minutes");
});

test("allocation figures show gauges, counter deltas and missing data with their span", async () => {
  const gauge = (mean: number, max: number) => ({ mean, max });
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, metrics: { ...ANSWER.metrics!, samples_since: "1970-01-01T00:00:01.000Z", sample_hosts: [{ host: "host", since: "1970-01-01T00:00:01.000Z" }], allocations_since: "1970-01-01T00:00:02.000Z", throttled_seconds: 42, allocations: [{ host: "host", scope: "host", since: "1970-01-01T00:00:02.000Z", used_cpu_millis: gauge(1500, 2000), used_memory: gauge(1073741824, 2147483648), declared_cpus: gauge(4, 6), declared_memory_mib: gauge(2048, 4096), ratio: gauge(1.2, 1.5), cpu_waiting: gauge(1, 2), memory_waiting: null, reclaims: 3, failed_reclaims: 7, freezes: 2, frozen_usec: 5000000 }] } } as StatsAnswer);
  render(page());
  const allocation = await screen.findByRole("region", { name: "Allocation figures" });
  expect(allocation.textContent).toContain("host · host");
  expect(allocation.textContent).toContain("samples: no data in this window");
  expect(allocation.textContent).toContain("1.2× / 1.5×");
  expect(allocation.textContent).toContain("no data");
  expect(allocation.textContent).toContain("since");
  expect(allocation.textContent).toContain("Reclaims3");
  expect(allocation.textContent).toContain("Failed reclaims7");
});

test("sampled host and overall figures distinguish missing data and pool attribution", async () => {
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, metrics: { ...ANSWER.metrics!, sampled_memory_gib_h: 7.3, throttled_seconds: null, host_totals: [{ host: "host", cpu_hours: 2.2, memory_gib_hours: 7.3, throttled_seconds: 42 }, { host: "other", cpu_hours: 0, memory_gib_hours: 0, throttled_seconds: null }] } } as StatsAnswer);
  render(page());
  await screen.findAllByText("gate / lint");
  expect(figure("Memory used")).toContain("7.3 GiB·h");
  const allocation = screen.getByRole("region", { name: "Allocation figures" });
  expect(allocation.textContent).toContain("host");
  expect(allocation.textContent).toContain("2.2 CPU·h");
  expect(allocation.textContent).toContain("7.3 GiB·h");
  expect(allocation.textContent).toContain("42s");
  expect(allocation.textContent).toContain("Per-pool samples: no data in this window.");
  expect(allocation.textContent).toContain("Throttled: no data");
});

// r[verify ui.stats-coverage]
test("sampled pool figures show both pools and when pool coverage starts", async () => {
  const since = "1970-01-01T00:00:05.000Z";
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, metrics: { ...ANSWER.metrics!, pool_totals: [
    { host: "host", pool: "tests", since, cpu_hours: 2.2, memory_gib_hours: 7.3, throttled_seconds: 42 },
    { host: "host", pool: "lent", since, cpu_hours: 1.5, memory_gib_hours: 2.8, throttled_seconds: null },
  ] } } as StatsAnswer);
  render(page());
  const allocation = await screen.findByRole("region", { name: "Allocation figures" });
  expect(within(allocation).getByText(/^host · tests:/).textContent).toContain(`2.2 CPU·h, 7.3 GiB·h, throttled 42s; samples since ${new Date(since).toLocaleString()}`);
  expect(within(allocation).getByText(/^host · lent:/).textContent).toContain("1.5 CPU·h, 2.8 GiB·h, throttled no data");
  expect(allocation.textContent).toContain("Samples without a pool are included only in host totals.");
  expect(allocation.textContent).not.toContain("Per-pool samples: no data in this window.");
});

// r[verify ui.stats-coverage]
test("missing metric store does not present ledger CPU hours as sampled use", async () => {
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, metrics: null });
  render(page());
  await screen.findAllByText("gate / lint");
  expect(figure("CPUs used")).toContain("no data");
  expect(figure("Memory used")).toContain("no data");
});

test("bounded sample span starts with the first included host sample", async () => {
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, metrics: { ...ANSWER.metrics!, samples_since: "1970-01-01T00:00:01.000Z", sample_hosts: [{ host: "host", since: "1970-01-01T00:00:05.000Z" }, { host: "other", since: "1970-01-01T00:00:04.000Z" }], allocations_since: null, throttled_seconds: 0, allocations: [] } });
  render(page());
  const allocation = await screen.findByRole("region", { name: "Allocation figures" });
  fireEvent.change(screen.getByLabelText("Window"), { target: { value: "1h" } });
  await waitFor(() => expect(api.stats).toHaveBeenLastCalledWith("window=1h"));
  expect(allocation.textContent).toContain(`Samples since ${new Date(4000).toLocaleString()}`);
  expect(allocation.textContent).not.toContain(`Samples since ${new Date(1000).toLocaleString()}`);
});

const PROJECT_JOB = (project: string, state: Job["state"] = "ended") =>
  ({ id: `${project}-${state}`, name: "x", kind: project === "other" ? "quint" : "container", state, outcome: null, source: { project, worktree: "/w" } }) as unknown as Job;

beforeEach(() => {
  window.history.replaceState(null, "", "/");
  window.scrollTo = vi.fn();
  vi.spyOn(api, "stats").mockResolvedValue(ANSWER);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const client = () => new QueryClient({ defaultOptions: { queries: { retry: false } } });
const page = (jobs: Job[] | undefined = [PROJECT_JOB("wrq"), PROJECT_JOB("other")]) => (
  <QueryClientProvider client={client()}>
    <Stats jobs={jobs} />
  </QueryClientProvider>
);
const card = () => screen.getByRole("region", { name: "Job overview" });
const sizeCard = () => screen.getByRole("region", { name: "Sizes" });
const names = () => [...card().querySelectorAll("tbody tr")].map((tr) => tr.querySelector("td")?.textContent);
const cells = (name: string) => [...(within(card()).getAllByRole("link", { name })[0]!.closest("tr") as HTMLElement).querySelectorAll("td")].map((td) => td.textContent);
const DEFAULT_ORDER = ["gate / lintorg/wrq", "lintorg/wrq", "TLAorg/wrq", "Quintorg/wrq", "gate / lintother"];
const heads = () => [...card().querySelectorAll("th")].map((th) => th.textContent);

test("the overview defaults to project then descending waste", async () => {
  render(page());
  await screen.findAllByText("gate / lint");
  expect(names()).toEqual(DEFAULT_ORDER);
});

test("default sorting keeps distinct, locale-equivalent projects together", async () => {
  const first = "Caf\u00e9";
  const second = "Cafe\u0301";
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, overview: [
    { ...WASTES, kind: "container", name: "high", project: first, waste_gib_h: 3 },
    { ...WASTES, kind: "container", name: "mid", project: second, waste_gib_h: 2 },
    { ...WASTES, kind: "container", name: "low", project: first, waste_gib_h: 1 },
  ] });
  render(page());
  await screen.findByRole("link", { name: "high" });
  expect(names()).toEqual([`mid${second}`, `high${first}`, `low${first}`]);
});

test("a_row_shows_runs_outcomes_declared_against_peak_memory_cpus_running_time_and_queue_wait", async () => {
  render(page());
  await screen.findAllByText("gate / lint");
  expect(heads()).toEqual(["Job", "Runs", "Pass / Fail / Other", "Memory (GiB)", "CPUs", "Run median", "Run p95", "Wait median", "Verdict", "Waste GiB·h"]);
  expect(cells("gate / lint")).toEqual(["gate / lintorg/wrq", "5", "5 / 0 / 0", "8peak 1.3", "2peak 1.5", "10m00s", "15m00s", "30s", "lower memory", "1.1"]);
  expect(cells("lint")[2]).toBe("11 / 1 / 0");
  expect(cells("lint")[8]).toBe("ok");
  expect(cells("Quint").slice(2, 4)).toEqual(["1 / 0 / 4", "—"]);
  expect(cells("TLA").slice(7, 9)).toEqual(["—", "—"]);
});

test.each([
  ["tla", "TLA", CAPPED, "needs a longer cap or a bounded model"],
  ["quint", "Quint", OOM, "needs the next size"],
] as const)("%s details request the model kind and retain the full table", async (kind, label, row, verdict) => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [PROJECT_JOB("wrq")] });
  const stats = vi.spyOn(api, "stats").mockImplementation(async (query) => query.includes(`kind=${kind}`) ? { ...ANSWER, names: [row] } : ANSWER);
  window.history.replaceState(null, "", `/stats/${kind}?window=24h`);
  render(<QueryClientProvider client={client()}><App /></QueryClientProvider>);
  const detail = await screen.findByRole("region", { name: `${label} job names` });
  expect(stats).toHaveBeenCalledWith(`kind=${kind}&window=24h`);
  expect(detail.textContent).toContain(verdict);
  expect(detail.textContent).toContain("twice the largest peak");
  expect(within(detail).getAllByRole("columnheader").map((th) => th.textContent)).toContain("Wait p95");
  expect(within(detail).getByRole("link", { name: row.name }).getAttribute("href")).toBe(`/jobs/${row.latest_job}`);
});

test("clicking_a_column_sorts_by_it_descending_then_ascending_and_a_name_column_sorts_by_text", async () => {
  render(page());
  await screen.findAllByText("gate / lint");
  fireEvent.click(within(card()).getByRole("button", { name: /^Runs/ }));
  expect(names()).toEqual(["lintorg/wrq", "gate / lintorg/wrq", "gate / lintother", "Quintorg/wrq", "TLAorg/wrq"]);
  const runs = [...card().querySelectorAll("th")].find((th) => th.textContent?.startsWith("Runs"));
  expect(runs?.getAttribute("aria-sort")).toBe("descending");
  fireEvent.click(within(card()).getByRole("button", { name: /^Runs/ }));
  expect(names()).toEqual(["TLAorg/wrq", "gate / lintorg/wrq", "gate / lintother", "Quintorg/wrq", "lintorg/wrq"]);
  expect(runs?.getAttribute("aria-sort")).toBe("ascending");
  fireEvent.click(within(card()).getByRole("button", { name: /^Job/ }));
  expect(names()).toEqual(["gate / lintorg/wrq", "gate / lintother", "lintorg/wrq", "Quintorg/wrq", "TLAorg/wrq"]);
  fireEvent.click(within(card()).getByRole("button", { name: /^Job/ }));
  expect(names()).toEqual(["TLAorg/wrq", "Quintorg/wrq", "lintorg/wrq", "gate / lintother", "gate / lintorg/wrq"]);
});

test("filter_choices_include_projects_older_than_the_bounded_jobs_page", async () => {
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, choices: { projects: ["older-only", "wrq"], kinds: ["container", "tla"], truncated: false } } as StatsAnswer);
  render(page([PROJECT_JOB("wrq")]));
  await screen.findAllByText("gate / lint");
  expect(within(screen.getByLabelText("Project")).getByRole("option", { name: "older-only" })).toBeTruthy();
  expect(within(screen.getByLabelText("Kind")).getByRole("option", { name: "tla" })).toBeTruthy();
});

test("a_filter_reads_the_answer_again_with_that_filter", async () => {
  const stats = vi.spyOn(api, "stats").mockResolvedValue(ANSWER);
  render(page());
  await screen.findAllByText("gate / lint");
  expect(stats).toHaveBeenLastCalledWith("window=all");
  fireEvent.change(screen.getByLabelText("Window"), { target: { value: "24h" } });
  await waitFor(() => expect(stats).toHaveBeenLastCalledWith("window=24h"));
  fireEvent.change(screen.getByLabelText("Project"), { target: { value: "wrq" } });
  expect([...(screen.getByLabelText("Kind") as HTMLSelectElement).options].map((o) => o.value)).toEqual(["", "container", "quint"]);
  fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "quint" } });
  fireEvent.change(screen.getByLabelText("Outcome"), { target: { value: "oom" } });
  await waitFor(() => expect(stats).toHaveBeenLastCalledWith("project=wrq&kind=quint&outcome=oom&window=24h"));
  expect([...(screen.getByLabelText("Project") as HTMLSelectElement).options].map((o) => o.value)).toEqual(["", "other", "wrq"]);
  fireEvent.change(screen.getByLabelText("Kind"), { target: { value: "" } });
  await waitFor(() => expect(stats).toHaveBeenLastCalledWith("project=wrq&outcome=oom&window=24h"));
});

test("a_filter_that_matches_nothing_says_so", async () => {
  vi.spyOn(api, "stats").mockResolvedValue({ window: "1h", runs: 0, names: [], overview: [], sizes: [], totals: { ...TOTALS, runs: 0, unused_share: null } });
  render(page());
  expect((await screen.findAllByText("No finished job matches")).length).toBe(2); // both tables say so
});

test("each TLA project links to its own names table and uses the path project", async () => {
  const model = { ...CAPPED, kind: "tla", name: null, declared_gib: null, peak_max_gib: null, peak_median_gib: null, peak_p95_gib: null, ratio: null } as const;
  const stats = vi.spyOn(api, "stats").mockImplementation(async (query) => ({
    ...ANSWER,
    overview: [{ ...model, project: "other" }, { ...model, project: "org/wrq" }],
    names: query.startsWith("project=org%2Fwrq&kind=tla&") ? [CAPPED] : [],
  }));
  const view = statsApp("/stats?window=24h");
  const links = await screen.findAllByRole("link", { name: "TLA", exact: true });
  expect(names()).toEqual(["TLAorg/wrq", "TLAother"]);
  expect(links.map((link) => link.getAttribute("href"))).toEqual([
    "/stats/tla/org%2Fwrq?window=24h", "/stats/tla/other?window=24h",
  ]);
  fireEvent.click(links[0]!);
  expect(await screen.findByRole("link", { name: "model" })).toBeTruthy();
  expect(screen.getByRole("link", { name: "Back to Stats overview" }).getAttribute("href")).toBe("/stats?window=24h");
  view.unmount();
  statsApp("/stats/tla/org%2Fwrq?project=other&kind=quint&window=24h");
  expect(await screen.findByRole("link", { name: "model" })).toBeTruthy();
  expect(stats).toHaveBeenLastCalledWith("project=org%2Fwrq&kind=tla&window=24h");
});

test("empty-project detail links are scoped, but the kind-wide TLA route is not", async () => {
  const empty = { ...CAPPED, name: "empty project model" };
  const stats = vi.spyOn(api, "stats").mockImplementation(async (query) => ({
    ...ANSWER,
    overview: [
      ...OVERVIEW,
      { ...OVERVIEW.find((row) => row.kind === "tla")!, project: "" },
      { ...WASTES, kind: "container", project: "", name: "empty project job" },
    ],
    names: new URLSearchParams(query).get("project") === "" ? [empty] : [empty, CAPPED],
  }));
  const view = statsApp("/stats");
  const links = await screen.findAllByRole("link", { name: "TLA", exact: true });
  const link = links.find((link) => link.getAttribute("href") === "/stats/tla/~")!;
  expect(link).toBeTruthy();
  fireEvent.click(link);
  expect(await screen.findByRole("link", { name: empty.name })).toBeTruthy();
  expect(screen.queryByRole("link", { name: CAPPED.name })).toBeNull();
  expect(stats).toHaveBeenLastCalledWith("project=&kind=tla&window=all");
  fireEvent.click(screen.getByRole("link", { name: "Back to Stats overview" }));
  fireEvent.click(await screen.findByRole("link", { name: "empty project job" }));
  expect(await screen.findByRole("region", { name: "empty project job" })).toBeTruthy();
  expect(stats).toHaveBeenLastCalledWith("project=&kind=container&window=all");
  view.unmount();
  statsApp("/stats/tla");
  expect(await screen.findByRole("link", { name: CAPPED.name })).toBeTruthy();
  expect(stats).toHaveBeenLastCalledWith("kind=tla&window=all");
});

test("overview links separate model kinds and same-named jobs by project", async () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [PROJECT_JOB("wrq")] });
  window.history.replaceState(null, "", "/stats");
  render(<QueryClientProvider client={client()}><App /></QueryClientProvider>);
  const overview = await screen.findByRole("region", { name: "Job overview" });
  const links = within(overview).getAllByRole("link");
  expect(links.map((link) => link.getAttribute("href"))).toEqual([
    "/stats/job/org%2Fwrq/gate%20%2F%20lint", "/stats/job/org%2Fwrq/lint", "/stats/tla/org%2Fwrq",
    "/stats/quint/org%2Fwrq", "/stats/job/other/gate%20%2F%20lint",
  ]);
  fireEvent.click(links[0]!);
  const detail = await screen.findByRole("region", { name: "gate / lint" });
  expect(api.stats).toHaveBeenLastCalledWith("project=org%2Fwrq&kind=container&window=all");
  expect(detail.textContent).toContain("org/wrq");
  expect(detail.textContent).toContain("Wait max");
  expect(within(detail).getByRole("link", { name: "Latest run" }).getAttribute("href")).toBe("/jobs/gate-last");
  expect(detail.textContent).toContain("could declare 3 GiB");
  expect(detail.textContent).toContain("Verdicts, first rule that fits");
  fireEvent.click(screen.getByRole("link", { name: "Back to Stats overview" }));
  expect(await screen.findByRole("region", { name: "Job overview" })).toBeTruthy();
});

function statsApp(url: string) {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [PROJECT_JOB("wrq")] });
  window.history.replaceState(null, "", url);
  return render(<QueryClientProvider client={client()}><App /></QueryClientProvider>);
}

const windowValue = () => (screen.getByLabelText("Window") as HTMLSelectElement).value;

test("the Stats tab resets detail filters and query-only Back and Forward restore them", async () => {
  statsApp("/stats/tla?project=wrq&window=24h");
  await screen.findByRole("region", { name: "TLA job names" });
  fireEvent.click(screen.getByRole("link", { name: "Stats" }));
  await screen.findByRole("region", { name: "Job overview" });
  expect(windowValue()).toBe("all");
  expect(api.stats).toHaveBeenLastCalledWith("window=all");
  fireEvent.change(screen.getByLabelText("Window"), { target: { value: "24h" } });
  expect(window.location.search).toBe("?window=24h");
  window.history.back();
  await waitFor(() => expect(windowValue()).toBe("all"));
  window.history.forward();
  await waitFor(() => expect(windowValue()).toBe("24h"));
  fireEvent.click(await screen.findByRole("link", { name: "TLA" }));
  const back = await screen.findByRole("link", { name: "Back to Stats overview" });
  expect(back.getAttribute("href")).toBe("/stats?window=24h");
  fireEvent.click(back);
  expect(windowValue()).toBe("24h");
});

test("a pending filter leaves the visible row linked to its applied window", async () => {
  vi.spyOn(api, "stats").mockImplementation((query) => query === "window=1h" ? new Promise(() => {}) : Promise.resolve(ANSWER));
  statsApp("/stats");
  await screen.findByRole("link", { name: "TLA" });
  fireEvent.change(screen.getByLabelText("Window"), { target: { value: "1h" } });
  const link = screen.getByRole("link", { name: "TLA" });
  expect(link.getAttribute("href")).toBe("/stats/tla/org%2Fwrq");
  fireEvent.click(link);
  await screen.findByRole("region", { name: "TLA job names" });
  expect(api.stats).toHaveBeenLastCalledWith("project=org%2Fwrq&kind=tla&window=all");
});

test.each([".", ".."])("job %s survives click-through and direct loading", async (name) => {
  vi.spyOn(api, "stats").mockResolvedValue({ ...ANSWER, overview: [{ ...WASTES, kind: "container", project: "wrq", name }] });
  const view = statsApp("/stats");
  const link = await screen.findByRole("link", { name, exact: true });
  const href = link.getAttribute("href")!;
  fireEvent.click(link);
  expect(window.location.pathname).toBe(href);
  expect(await screen.findByRole("region", { name, exact: true })).toBeTruthy();
  view.unmount();
  statsApp(href);
  expect(await screen.findByRole("region", { name, exact: true })).toBeTruthy();
});

test("the_answer_is_read_again_when_the_number_of_ended_jobs_changes_and_not_before_the_first_poll", async () => {
  const stats = vi.spyOn(api, "stats").mockResolvedValue(ANSWER);
  const shared = client();
  const view = (jobs: Job[] | undefined) => (
    <QueryClientProvider client={shared}>
      <Stats jobs={jobs} />
    </QueryClientProvider>
  );
  const first = render(view(undefined));
  expect(stats).not.toHaveBeenCalled();
  first.rerender(view([PROJECT_JOB("wrq")]));
  await screen.findAllByText("gate / lint");
  expect(stats).toHaveBeenCalledTimes(1);
  first.rerender(view([PROJECT_JOB("wrq"), PROJECT_JOB("wrq", "running")])); // unchanged: a running job is not ended
  expect(stats).toHaveBeenCalledTimes(1);
  first.rerender(view([PROJECT_JOB("wrq"), PROJECT_JOB("wrq", "paused")]));
  await waitFor(() => expect(stats).toHaveBeenCalledTimes(2)); // a paused job counts in the answer
});

test("stats_refreshes_only_when_the_newest_ended_job_changes", async () => {
  const stats = vi.spyOn(api, "stats").mockResolvedValue(ANSWER);
  const shared = client();
  const first = PROJECT_JOB("wrq");
  const older = Array.from({ length: 99 }, (_, n) => ({ ...first, id: `older-${n}` }));
  const view = (job: Job) => <QueryClientProvider client={shared}><Stats jobs={[job, ...older]} /></QueryClientProvider>;
  const rendered = render(view(first));
  await screen.findAllByText("gate / lint");
  rendered.rerender(view({ ...first }));
  expect(stats).toHaveBeenCalledTimes(1);
  rendered.rerender(view({ ...first, id: "newest" }));
  await waitFor(() => expect(stats).toHaveBeenCalledTimes(2));
});

test("an_error_is_shown", async () => {
  vi.spyOn(api, "stats").mockRejectedValue(new Error("/api/v1/stats: 500"));
  render(page());
  expect(await screen.findByText("Could not load stats: /api/v1/stats: 500")).toBeTruthy();
});

test("the_stats_tab_sits_next_to_ended_jobs_and_opens_the_page", async () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [PROJECT_JOB("wrq")] });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  window.history.replaceState(null, "", "/");
  render(
    <QueryClientProvider client={client()}>
      <App />
    </QueryClientProvider>,
  );
  const tabs = [...screen.getByRole("navigation").querySelectorAll("a")].map((a) => [a.textContent?.trim(), a.getAttribute("href")]);
  expect(tabs).toEqual([["Hosts", "/hosts"], ["Ended jobs", "/ended"], ["Stats", "/stats"], ["Updates", "/updates"]]);
  fireEvent.click(screen.getByRole("link", { name: "Stats" }));
  expect(await screen.findAllByText("gate / lint")).toBeTruthy();
  expect(window.location.pathname).toBe("/stats");
  expect(screen.getByRole("link", { name: "Stats" }).getAttribute("aria-current")).toBe("page");
});

const numbers = (over: Partial<StatsName>) => row({ kind: "container", ...over });

test("verdict_rules", () => {
  // Out of memory comes before everything else, and a container job has no size to move up.
  expect(verdict(numbers({ kind: "tla", runs: 5, outcomes: { oom: 4, passed: 1 } })).text).toBe("reaches its memory limit in 4 of 5 runs: needs the next size");
  expect(verdict(numbers({ runs: 1, outcomes: { oom: 1 } })).text).toBe("reaches its memory limit in 1 of 1 run: needs a larger memory declaration");
  // The time cap: every run stopped at it (a pause the owner chose is counted apart and is not the cap).
  const capped = { kind: "quint", runs: 2, outcomes: { at_cap: 2 }, cap_s: 300, running_s: { median: 290, p95: 300, max: 300 } };
  expect(verdict(numbers(capped)).text).toBe("stops at its time cap in every run: needs a longer cap or a bounded model");
  expect(verdict(numbers({ ...capped, outcomes: { at_cap: 1, passed: 1 } })).text).not.toContain("time cap");
  expect(verdict(numbers({ ...capped, outcomes: { paused: 2 } })).text).not.toContain("time cap");
  // Over-declared: half the declaration would still be twice the largest peak.
  expect(verdict(numbers({ declared_gib: 8, peak_max_gib: 1.3 })).text).toBe("declared 8 GiB, peak never above 1.3 GiB: could declare 3 GiB");
  expect(verdict(numbers({ declared_gib: 4, peak_max_gib: 2 })).text).toBe("sized about right: peak 2 GiB of 4 GiB");
  // A declaration of 1 GiB cannot go lower, whatever the peak.
  expect(verdict(numbers({ declared_gib: 1, peak_max_gib: 0.1 })).text).toBe("sized about right: peak 102 MiB of 1 GiB");
  // No reading of memory at all.
  expect(verdict(numbers({ peak_max_gib: 0, ratio: null })).text).toBe("no memory reading: cannot judge the declaration");
});

const figure = (label: string) => {
  const term = within(screen.getByRole("region", { name: "Host totals" })).getByText(label);
  return term.nextElementSibling?.textContent?.replace(/\s+/g, " ").trim();
};

test("the_host_totals_show_memory_and_cpus_reserved_against_used_idle_cpus_and_the_time_bound", async () => {
  render(page());
  await screen.findAllByText("gate / lint");
  expect(figure("Memory reserved")).toBe("12.3 GiB·h");
  expect(figure("Memory used")).toBe("no data GiB·h");
  expect(figure("Reserved memory never used")).toBe("80%");
  expect(figure("Memory-bound")).toBe("12% of the time");
  expect(figure("CPUs reserved")).toBe("3.0 CPU·h");
  expect(figure("CPUs used")).toBe("1.3 CPU·h");
  expect(figure("CPUs idle")).toBe("13.0 CPU·h");
  expect(figure("CPU-bound")).toBe("3% of the time");
  const totals = screen.getByRole("region", { name: "Host totals" });
  expect(totals.textContent).toContain("20 runs counted, over 2.0 h of 8 CPUs.");
  expect(totals.textContent).toContain("all time");
  expect(totals.textContent).toContain("over a short window the idle figure is rough");
});

test("the_totals_follow_the_window_and_say_so_when_no_run_was_metered", async () => {
  const stats = vi.spyOn(api, "stats").mockImplementation(async (query) => ({ ...ANSWER, window: new URLSearchParams(query).get("window")!, totals: { ...TOTALS, runs: 0, unused_share: null, reserved_gib_h: 0, used_gib_h: 0 } }));
  render(page());
  await screen.findAllByText("gate / lint");
  expect(figure("Reserved memory never used")).toBe("—");
  expect(screen.getByRole("region", { name: "Host totals" }).textContent).toContain("No run in the window has its use metered yet.");
  fireEvent.change(screen.getByLabelText("Window"), { target: { value: "1h" } });
  await waitFor(() => expect(stats).toHaveBeenLastCalledWith("window=1h"));
  await waitFor(() => expect(screen.getByRole("region", { name: "Host totals" }).textContent).toContain("last hour"));
});

test("the_size_table_has_the_same_columns_in_the_api_order_and_sorts_on_its_own", async () => {
  render(page());
  await screen.findAllByText("gate / lint");
  const sizeNames = () => [...sizeCard().querySelectorAll("tbody tr")].map((tr) => tr.querySelector("td")?.textContent);
  const sizeHeads = [...sizeCard().querySelectorAll("th")].map((th) => th.textContent);
  expect(sizeHeads).toEqual(["Size", "Verdict", "Runs", "Pass", "Fail", "Pause", "At cap", "OOM", "Declared", "Peak max", "Peak median", "Peak p95", "Ratio", "CPUs", "Run median", "Run p95", "Run max", "Cap", "Wait median", "Wait p95", "Waste GiB·h"]);
  expect(sizeNames()).toEqual(["small", "big", "container"]);
  expect(sizeCard().querySelectorAll("th[aria-sort]").length).toBe(0);
  // A size is no link, and its verdict reads as a name's does.
  expect(within(sizeCard()).queryAllByRole("link").length).toBe(0);
  const small = [...sizeCard().querySelectorAll("tbody tr")][0]!.querySelectorAll("td");
  expect(small[1]!.textContent).toBe("reaches its memory limit in 4 of 7 runs: needs the next size");
  expect(small[2]!.textContent).toBe("7");
  fireEvent.click(within(sizeCard()).getByRole("button", { name: /^Runs/ }));
  expect(sizeNames()).toEqual(["container", "small", "big"]);
  // The first column sorts by size, small to big, containers last, and not by name.
  fireEvent.click(within(sizeCard()).getByRole("button", { name: /^Size/ }));
  expect(sizeNames()).toEqual(["small", "big", "container"]);
  fireEvent.click(within(sizeCard()).getByRole("button", { name: /^Size/ }));
  expect(sizeNames()).toEqual(["container", "big", "small"]);
  expect(names()).toEqual(DEFAULT_ORDER); // the overview keeps its own order
});

test("a_pause_and_a_stop_at_the_cap_have_their_own_columns_and_filter_names", async () => {
  render(page());
  const sizes = await screen.findByRole("region", { name: "Sizes" });
  expect(within(sizes).getByRole("columnheader", { name: "Pause" })).toBeTruthy();
  expect(within(sizes).getByRole("columnheader", { name: "At cap" })).toBeTruthy();
  expect([...screen.getByLabelText("Outcome").querySelectorAll("option")].map((o) => o.textContent)).toContain("at_cap");
});
