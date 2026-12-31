// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { existsSync, readFileSync } from "node:fs";
import { App } from "../src/App";
import { Ended } from "../src/pages/Ended";
import { api, type HistoryJob, type Job, type JobDetail } from "../src/api/api";

const NOW = Date.UTC(2026, 10, 17, 12, 0, 0);
const WORKTREE = "/home/dev/projects/wrq/w1193";
const LONG_ID = "0123456789abcdef0123456789abcdef";

const ended = (over: Partial<HistoryJob>): HistoryJob => ({
  id: "j", name: "check", kind: "container", state: "ended", outcome: "passed", priority: 5, source: { project: "wrq", worktree: WORKTREE }, host: "host",
  cpus: 2, cpu_ids: [], mem_gib: 1, queued_s_ago: 0, elapsed_s: 90, position: null, lines: 0, live: false, note: null, hold: null, pause_requested: false,
  ended_at: new Date(NOW - 2 * 3600_000).toISOString(), peak_mem_gib: 1, ...over,
});

const FAILED = ended({ id: "fail", name: "tests", outcome: "failed", exit_code: 12, note: "step unit failed", elapsed_s: 125, ended_at: new Date(NOW - 2 * 3600_000 ).toISOString()});
const EXPECTED = ended({ id: LONG_ID, name: "model", kind: "tla", spec: "Demo", size: "small", outcome: "passed", expected: "Invariant X is violated", elapsed_s: 3725, host: "host", cpu_ids: [0, 1, 2, 3], ended_at: new Date(NOW - 60_000 ).toISOString()});
const ERRORED = ended({ id: "err", name: "build", outcome: "error", note: "host lost; resubmit", ended_at: new Date(NOW - 3 * 86_400_000 ).toISOString()});
const PASSED = ended({ id: "pass", name: "lint", outcome: "passed", ended_at: new Date(NOW - 30_000 ).toISOString()});

const DETAIL = {
  ...EXPECTED,
  tla: { running_s: 3725, cap_s: 7200, levels: [], progress: { depth: 14, generated: 30_000_000, distinct: 12_400_000, queue: 0, estimate: { state: "withheld", reason: "done" } }, estimate_note: null, coarse: false, probe: null },
} as unknown as JobDetail;

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"], now: NOW });
  vi.spyOn(api, "job").mockResolvedValue(DETAIL);
  window.scrollTo = vi.fn();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const page = (jobs: Job[] = []) => (
  <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
    <Ended jobs={jobs} />
  </QueryClientProvider>
);
const card = () => screen.getByRole("region", { name: "Ended jobs" });
const row = (id: string) => card().querySelector(`[data-job="${id}"]`) as HTMLElement;
const ids = () => [...card().querySelectorAll("[data-job]")].map((r) => r.getAttribute("data-job"));
/** `n` ended jobs, `job-0` the newest. */
const many = (n: number) => Array.from({ length: n }, (_, i) => ended({ id: `job-${i}`, name: `n${i}`, ended_at: new Date(NOW - i * 1000 ).toISOString()}));
/** The API's page of `jobs` (newest first), as `limit` and `offset` of the query cut it, with `total` the whole list. */
const served = (jobs: HistoryJob[], total = jobs.length) => async (query: string) => {
  const arg = (key: string) => Number(new URLSearchParams(query).get(key));
  return { total, jobs: jobs.slice(arg("offset"), arg("offset") + arg("limit")) };
};

test("ended_rows_show_written_bytes_including_zero_and_unknown", async () => {
  vi.spyOn(api, "history").mockImplementation(served([
    ended({ id: "large", written_bytes: 1_610_612_736 }),
    ended({ id: "zero", written_bytes: 0 }),
    ended({ id: "unknown" }),
  ]));
  render(page());
  await screen.findByText("written 1.5 GiB");
  expect(within(row("zero")).getByText("written 0 B")).toBeTruthy();
  expect(within(row("unknown")).getByText("written —")).toBeTruthy();
});

// r[verify ui.ended-jobs]
test("ended_jobs_show_outcome_exit_code_and_explanation", async () => {
  vi.spyOn(api, "history").mockImplementation(served([PASSED, EXPECTED, FAILED, ERRORED]));
  render(page());
  await screen.findByText("tests");
  expect(ids()).toEqual(["pass", LONG_ID, "fail", "err"]); // in the order the API sends: newest first
  const failed = row("fail");
  expect(within(failed).getByText("failed")).toBeTruthy();
  expect(within(failed).getByText("exit 12")).toBeTruthy();
  expect(within(failed).getByText("step unit failed")).toBeTruthy();
  expect(within(row(LONG_ID)).getByText("as expected: Invariant X is violated")).toBeTruthy();
  expect(within(row("err")).getByText("error")).toBeTruthy();
  expect(within(row("err")).getByText("host lost; resubmit")).toBeTruthy();
  // A passed container job has nothing to explain and no exit code to show.
  expect(within(row("pass")).queryByText(/^exit /)).toBeNull();
  // The columns, with the host and slot under the duration, states for a model, the time and how long ago.
  expect([...card().querySelectorAll("th")].map((th) => th.textContent)).toEqual(["Job", "Outcome", "Duration", "States", "Ended", ""]);
  const model = row(LONG_ID);
  expect(within(model).getByText("1h02m")).toBeTruthy();
  expect(within(model).getByText("host · 0–3")).toBeTruthy();
  expect(await within(model).findByText("12.4M")).toBeTruthy();
  expect(within(model).getByText("depth 14")).toBeTruthy();
  expect(within(model).getByText("1m ago")).toBeTruthy();
  expect(within(failed).getByText("2h ago")).toBeTruthy();
  expect(within(row("err")).getByText("3d ago")).toBeTruthy();
  expect(api.job).not.toHaveBeenCalledWith("fail"); // a container job has no states
});

test("the_pager_shows_the_range_and_pages", async () => {
  const history = vi.spyOn(api, "history").mockImplementation(served(many(23)));
  render(page());
  await screen.findByText("n0");
  expect(ids().length).toBe(10);
  expect(screen.getByText("1-10 of 23")).toBeTruthy();
  expect(screen.getByText("page 1 of 3")).toBeTruthy();
  // Scope role queries to the pager instead of traversing every job row's buttons.
  const pager = within(card().querySelector("footer") as HTMLElement);
  expect((pager.getByRole("button", { name: "Previous page" }) as HTMLButtonElement).disabled).toBe(true);
  expect(history).toHaveBeenLastCalledWith("limit=10&offset=0"); // a page is read, never the whole list
  fireEvent.click(pager.getByRole("button", { name: "Next page" }));
  expect(await pager.findByText("11-20 of 23")).toBeTruthy();
  expect(screen.getByText("page 2 of 3")).toBeTruthy();
  expect(ids()[0]).toBe("job-10");
  expect(history).toHaveBeenLastCalledWith("limit=10&offset=10");
  fireEvent.click(pager.getByRole("button", { name: "Next page" }));
  expect(await pager.findByText("21-23 of 23")).toBeTruthy();
  expect(ids()).toEqual(["job-20", "job-21", "job-22"]);
  expect((pager.getByRole("button", { name: "Next page" }) as HTMLButtonElement).disabled).toBe(true);
  fireEvent.click(pager.getByRole("button", { name: "Previous page" }));
  expect(await pager.findByText("11-20 of 23")).toBeTruthy();
});

// r[verify ui.ended-jobs]
test("a_page_past_the_end_after_the_list_shrinks_goes_back_to_the_last_page", async () => {
  const history = vi.spyOn(api, "history").mockImplementation(served(many(23)));
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = (jobs: Job[]) => (
    <QueryClientProvider client={client}>
      <Ended jobs={jobs} />
    </QueryClientProvider>
  );
  const first = render(view([PASSED]));
  await screen.findByText("n0");
  const pager = within(card().querySelector("footer") as HTMLElement);
  fireEvent.click(pager.getByRole("button", { name: "Next page" }));
  fireEvent.click(await pager.findByRole("button", { name: "Next page" }));
  await pager.findByText("21-23 of 23");
  history.mockImplementation(served(many(12)));
  first.rerender(view([PASSED, PASSED])); // the number of ended jobs changed: read again
  expect(await pager.findByText("11-12 of 12")).toBeTruthy();
  expect(screen.getByText("page 2 of 2")).toBeTruthy();
});

test("an_empty_list_says_so_and_has_no_pager_range", async () => {
  vi.spyOn(api, "history").mockResolvedValue({ total: 0, jobs: [] });
  render(page());
  expect(await screen.findByText("No job has ended yet")).toBeTruthy();
  expect(screen.getByText("page 1 of 1")).toBeTruthy();
  expect(screen.getByText("0 of 0")).toBeTruthy();
});

test("a_job_that_stops_running_appears_on_the_ended_page_without_a_reload", async () => {
  const running = ended({ id: "was-running", name: "soon", state: "running", outcome: null, ended_at: null });
  const history = vi.spyOn(api, "history").mockResolvedValue({ total: 1, jobs: [PASSED] });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = (jobs: Job[]) => (
    <QueryClientProvider client={client}>
      <Ended jobs={jobs} />
    </QueryClientProvider>
  );
  const view1 = render(view([running, PASSED]));
  await screen.findByText("lint");
  expect(ids()).toEqual(["pass"]);
  expect(history).toHaveBeenCalledTimes(1);
  // An unchanged poll does not fetch again; the job leaving Running does.
  view1.rerender(view([running, PASSED]));
  expect(history).toHaveBeenCalledTimes(1);
  history.mockResolvedValue({ total: 2, jobs: [{ ...running, state: "ended", outcome: "passed", ended_at: new Date(NOW ).toISOString()}, PASSED] });
  view1.rerender(view([{ ...running, state: "ended", outcome: "passed" }, PASSED]));
  await waitFor(() => expect(ids()).toEqual(["was-running", "pass"]));
  expect(history).toHaveBeenCalledTimes(2);
});

test("no_full_job_id_or_absolute_path_is_shown", async () => {
  vi.spyOn(api, "history").mockResolvedValue({ total: 2, jobs: [EXPECTED, FAILED] });
  render(page());
  await screen.findByText("model");
  const text = card().textContent ?? "";
  expect(text).not.toContain(LONG_ID);
  expect(text).not.toContain(LONG_ID.slice(0, 12));
  expect(within(row(LONG_ID)).getByText("model").getAttribute("title")).toBe(`${LONG_ID} · Demo`);
  expect(text).not.toContain(WORKTREE);
  expect(text).not.toContain("/home/dev");
  expect(text).toContain("wrq/w1193"); // the last two parts of the worktree
});

test("the_chart_and_log_buttons_open_the_job_and_a_model_job_alone_has_a_chart", async () => {
  vi.spyOn(api, "history").mockResolvedValue({ total: 2, jobs: [EXPECTED, FAILED] });
  render(page());
  await screen.findByText("model");
  expect(within(row(LONG_ID)).getAllByRole("button").map((b) => b.getAttribute("aria-label")).filter((name) => name === "Chart" || name === "Log")).toEqual(["Chart", "Log"]);
  expect(within(row("fail")).getAllByRole("button").map((b) => b.getAttribute("aria-label")).filter((name) => name === "Chart" || name === "Log")).toEqual(["Log"]);
  fireEvent.click(within(row("fail")).getByRole("button", { name: "Log" }));
  expect(window.location.pathname).toBe("/jobs/fail");
});

test("the_list_is_not_read_before_the_first_poll_lands", async () => {
  const history = vi.spyOn(api, "history").mockResolvedValue({ total: 1, jobs: [PASSED] });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const view = (jobs: Job[] | undefined) => (
    <QueryClientProvider client={client}>
      <Ended jobs={jobs} />
    </QueryClientProvider>
  );
  const first = render(view(undefined));
  expect(history).not.toHaveBeenCalled();
  first.rerender(view([PASSED]));
  await screen.findByText("lint");
  expect(history).toHaveBeenCalledTimes(1);
});

const app = (client = new QueryClient({ defaultOptions: { queries: { retry: false } } })) => (
  <QueryClientProvider client={client}>
    <App />
  </QueryClientProvider>
);
const tabs = () => [...screen.getByRole("navigation").querySelectorAll("a")].map((a) => [a.textContent?.trim(), a.getAttribute("href")]);
const mockApp = () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [] });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  vi.spyOn(api, "history").mockImplementation(served([PASSED]));
  vi.spyOn(api, "config").mockResolvedValue({ host: "host", loaded_ms: NOW, config: {} } as Awaited<ReturnType<typeof api.config>>);
};

test("the_jobs_poll_requests_the_bounded_first_page", async () => {
  const fetcher = vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("[]", { status: 200 }));
  expect(await api.jobs()).toEqual({ jobs: [] });
  expect(fetcher).toHaveBeenCalledWith("/api/v1/jobs?limit=200", expect.anything());
});

// r[verify ui.queue-snapshot]
test("the_bounded_poll_continues_when_the_first_page_cannot_fit_all_active_jobs", async () => {
  const active = Array.from({ length: 200 }, (_, n) => ({ ...PASSED, id: `active-${n}`, state: "queued" }));
  const older = many(100);
  const epoch = "a".repeat(32);
  const fetcher = vi.spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(new Response(JSON.stringify(active), { headers: { "X-Wrq-Next-Before": "active-199", "X-Wrq-Snapshot-Age-Ms": "27000", "X-Wrq-Snapshot": `${epoch}:1` } }))
    .mockResolvedValueOnce(new Response(JSON.stringify(older), { headers: { "X-Wrq-Next-Before": "job-99", "X-Wrq-Snapshot-Age-Ms": "100", "X-Wrq-Snapshot": `${epoch}:2` } }));
  const result = await api.jobs();
  expect(result.jobs.length).toBe(300);
  expect(result.snapshotAgeMs).toBe(27000);
  expect(result.jobs[0]?.snapshot).toEqual({ epoch, seq: 1 });
  expect(result.jobs[200]?.snapshot).toEqual({ epoch, seq: 2 });
  expect(fetcher).toHaveBeenCalledTimes(2);
  expect(fetcher).toHaveBeenLastCalledWith("/api/v1/jobs?limit=200&before=active-199", expect.anything());
});

// r[verify ui.snapshot-age]
test("the_queue_keeps_showing_the_cached_snapshot_age_after_a_failed_refresh", async () => {
  mockApp();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const running: Job = { ...PASSED, name: "cached running job", state: "running", outcome: null };
  vi.mocked(api.jobs).mockResolvedValue({ jobs: [running], snapshotAgeMs: 27000 });
  window.history.replaceState(null, "", "/");
  render(app(client));
  expect(await screen.findByText("stale · 27s")).toBeTruthy();
  vi.setSystemTime(NOW + 5000);
  vi.mocked(api.jobs).mockRejectedValue(new Error("refresh failed"));
  await client.invalidateQueries({ queryKey: ["jobs"] });
  expect(await screen.findByText("unreachable · refresh failed")).toBeTruthy();
  expect(screen.getByText("stale · 32s")).toBeTruthy();
  expect(screen.getByText("cached running job")).toBeTruthy();
});

// r[verify ui.snapshot-age]
test("the_phone_alert_explains_stale_data_and_reports_a_recent_snapshot_on_error", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: true, addEventListener: vi.fn(), removeEventListener: vi.fn() }));
  mockApp();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  vi.mocked(api.jobs).mockResolvedValue({ jobs: [], snapshotAgeMs: 27000 });
  window.history.replaceState(null, "", "/");
  render(app(client));
  fireEvent.click(await screen.findByText("stale · 27s"));
  expect(screen.getByText("Last snapshot: 27s ago")).toBeTruthy();
  vi.mocked(api.jobs).mockResolvedValue({ jobs: [], snapshotAgeMs: 3000 });
  await client.invalidateQueries({ queryKey: ["jobs"] });
  await waitFor(() => expect(screen.queryByText("stale · 27s")).toBeNull());
  vi.mocked(api.jobs).mockRejectedValue(new Error("refresh failed"));
  await client.invalidateQueries({ queryKey: ["jobs"] });
  fireEvent.click(await screen.findByText("Unreachable"));
  expect(screen.getByText("Last snapshot: 3s ago")).toBeTruthy();
});

test("the_ended_page_refreshes_only_when_the_newest_ended_job_changes", async () => {
  const history = vi.spyOn(api, "history").mockResolvedValue({ total: 1, jobs: [PASSED] });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const older = many(99);
  const view = (job: HistoryJob) => <QueryClientProvider client={client}><Ended jobs={[job, ...older]} /></QueryClientProvider>;
  const rendered = render(view(PASSED));
  await screen.findByText("lint");
  rendered.rerender(view({ ...PASSED }));
  expect(history).toHaveBeenCalledTimes(1);
  rendered.rerender(view({ ...PASSED, id: "newest", ended_at: new Date(NOW ).toISOString()}));
  await waitFor(() => expect(history).toHaveBeenCalledTimes(2));
  rendered.rerender(view({ ...PASSED, id: "newest", ended_at: new Date(NOW + 1 ).toISOString()}));
  await waitFor(() => expect(history).toHaveBeenCalledTimes(3));
});

test("the_top_bar_has_hosts_ended_jobs_stats_and_updates_but_not_history_or_host_config", async () => {
  mockApp();
  window.history.replaceState(null, "", "/");
  render(app());
  expect(tabs()).toEqual([["Hosts", "/hosts"], ["Ended jobs", "/ended"], ["Stats", "/stats"], ["Updates", "/updates"]]);
  expect(screen.queryByRole("link", { name: "History" })).toBeNull();
  expect(within(screen.getByRole("navigation")).queryByText("Host config")).toBeNull();
  fireEvent.click(screen.getByRole("link", { name: "Ended jobs" }));
  expect(await screen.findByText("lint")).toBeTruthy();
  expect(window.location.pathname).toBe("/ended");
  expect(screen.getByRole("link", { name: "Ended jobs" }).getAttribute("aria-current")).toBe("page");
  expect(screen.getByRole("region", { name: "Ended jobs" })).toBeTruthy();
});

test("there_is_no_history_route_and_no_redirect", async () => {
  mockApp();
  window.history.replaceState(null, "", "/history");
  render(app());
  await screen.findByRole("region", { name: "Running" }); // an unknown path shows the front page
  expect(window.location.pathname).toBe("/history"); // and goes nowhere
  expect(screen.queryByRole("region", { name: "Ended jobs" })).toBeNull();
  expect(screen.queryByRole("region", { name: "History" })).toBeNull();
  const src = (file: string) => readFileSync(`src/${file}`, "utf8");
  expect(existsSync("src/History.tsx")).toBe(false);
  expect(src("App.tsx")).not.toMatch(/history|navigate\([^)]*true\)/i);
  expect(src("lib/router.ts")).not.toContain("replaceState");
});

test("host_config_is_an_icon_only_button_at_the_right_end_of_the_bar", async () => {
  mockApp();
  window.history.replaceState(null, "", "/");
  const view = render(app());
  const header = view.container.querySelector("header") as HTMLElement;
  const button = within(header).getByRole("link", { name: "Host config" });
  expect(button.textContent).toBe(""); // icon only
  expect(button.getAttribute("title")).toBe("Host config");
  expect(button.querySelector("svg")).toBeTruthy();
  expect(button.getAttribute("aria-current")).toBeNull();
  // The last element of the bar, after the queue hold button.
  const bar = header.firstElementChild as HTMLElement;
  expect(bar.lastElementChild).toBe(button);
  fireEvent.click(button);
  expect(await screen.findByText(/^Host config · host/)).toBeTruthy();
  expect(window.location.pathname).toBe("/config");
  const active = within(header).getByRole("link", { name: "Host config" });
  expect(active.getAttribute("aria-current")).toBe("page");
  expect(active.className).toContain("bg-zinc-100"); // the same active style as a tab
  expect(within(header).getByRole("link", { name: "Hosts" }).getAttribute("aria-current")).toBeNull();
});

test("an ended pool job shows its CPU quota next to the host", async () => {
  vi.spyOn(api, "history").mockImplementation(served([ended({ id: "pooled", name: "tests", cpus: 4, pool_size: 16 })]));
  render(page());
  expect(await within(await screen.findByRole("region", { name: "Ended jobs" })).findByText("host:general 4 CPUs")).toBeTruthy();
});
