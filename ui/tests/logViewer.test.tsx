// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { JobPage } from "../src/pages/JobPage";
import { LogViewer } from "../src/components/LogViewer";
import { api, type LogPage } from "../src/api/api";

type Entry = { text: string; stream: string; service: string };
const LOG: Entry[] = [
  { text: "test a ... ok", stream: "stdout", service: "job" },
  { text: "LOG:  checkpoint starting", stream: "stderr", service: "db" },
  { text: "ERROR:  relation \"x\" does not exist", stream: "stderr", service: "db" },
  { text: "test b ... FAILED", stream: "stdout", service: "job" },
  { text: "thread 'x' panicked at src/lib.rs:3:5", stream: "stderr", service: "job" },
  { text: "Compiling wrq v0.1.0", stream: "stderr", service: "job" },
];
let asked: string[] = [];

/** The page the log API serves for a filter: `service` keeps one service's lines. */
function page(entries: Entry[], from: number, length: number, filter: string, withServices: boolean): LogPage {
  const only = /service=([^&]+)/.exec(filter)?.[1];
  const kept = entries.filter((e) => !only || e.service === decodeURIComponent(only));
  const lines = kept.slice(from, from + length);
  const counts: Record<string, number> = {};
  for (const e of entries) counts[e.service] = (counts[e.service] ?? 0) + 1;
  return {
    from, count: lines.length, total: kept.length, lines: lines.map((e) => e.text), streams: lines.map((e) => e.stream),
    ...(withServices ? { services: lines.map((e) => e.service), service_counts: counts } : {}),
    sequences: [], reset: false, ended: true,
  };
}

function serve(withServices = true) {
  vi.spyOn(api, "log").mockImplementation(async (_id, from, length, filter) => {
    asked.push(filter);
    return page(LOG, from, length, filter, withServices);
  });
}

/** The cell holding exactly `text` (its title; a text query would fold the double space of a Postgres line). */
const cell = (text: string) => Array.from(document.querySelectorAll<HTMLElement>("[title]")).find((e) => e.title === text) ?? null;
const row = (text: string) => cell(text)!.closest(".log-row") as HTMLElement;

beforeEach(() => {
  asked = [];
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("EventSource", class { onopen = null; onmessage = null; onerror = null; close() {} });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

const viewer = (extra: object = {}) => <LogViewer jobId="job" live={false} state="ended" jumpTo={null} {...extra} />;

test("three attempts load earlier sections only on opening and keep the live log", async () => {
  const detail = { id: "job", name: "model", kind: "tla", state: "running", source: { project: "p", worktree: "w" }, host: "h", priority: 1, attempt_number: 2, attempt_started_at: "1970-01-01T00:00:01.000Z", elapsed_s: 10, queued_s_ago: 0, steps: [], series: [], cpus: 1, mem_gib: 1, peak_mem_gib: 0, last_output_s_ago: null, attempts: [
    { attempt: 0, ran_s: 30, started_at: "1970-01-01T00:00:01.000Z", ended_at: "1970-01-01T00:00:31.000Z", waited_s: 20 },
    { attempt: 1, ran_s: 40, started_at: "1970-01-01T00:00:51.000Z", ended_at: "1970-01-01T00:01:31.000Z", waited_s: 10 },
  ] };
  vi.spyOn(api, "job").mockResolvedValue(detail as never);
  const current = vi.spyOn(api, "log").mockResolvedValue(page(LOG, 0, 200, "", true));
  const old = vi.spyOn(api, "attemptLog").mockImplementation(async (_id, number) => page([{ text: `old ${number}`, stream: "stdout", service: "" }], 0, 200, "", true));
  render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}><JobPage id="job" /></QueryClientProvider>);
  await screen.findByText(/Attempt 3 · current log · started/);
  expect(current).toHaveBeenCalled();
  expect(old).not.toHaveBeenCalled();
  const first = screen.getByText(/Attempt 1 · started/).closest("details")!;
  fireEvent.click(within(first).getByText(/Attempt 1 · started/));
  await within(first).findByText("old 1");
  expect(old).toHaveBeenCalledTimes(1);
  fireEvent.click(within(first).getByText(/Attempt 1 · started/));
  await waitFor(() => expect(first.open).toBe(false));
  fireEvent.click(within(first).getByText(/Attempt 1 · started/));
  await within(first).findByText("old 1");
  expect(old).toHaveBeenCalledTimes(1);
  const second = screen.getByText(/Attempt 2 · started/).closest("details")!;
  fireEvent.click(within(second).getByText(/Attempt 2 · started/));
  await within(second).findByText("old 2");
  expect(within(first).queryByLabelText("Search the log")).toBeNull();
  expect(within(first).queryByText("Raw")).toBeNull();
  expect(screen.getByLabelText("Search the log")).toBeTruthy();
  expect(within(first).getByRole("region", { name: "Attempt 1 log lines" })).toBeTruthy();
  expect(within(second).getByRole("region", { name: "Attempt 2 log lines" })).toBeTruthy();
  expect(screen.getByRole("region", { name: "Current log lines" })).toBeTruthy();
});

// r[verify ui.attempt-viewer]
test("only the current live viewer connects to the current tail", async () => {
  const opened: string[] = [];
  vi.stubGlobal("EventSource", class { onopen = null; onmessage = null; onerror = null; constructor(url: string) { opened.push(url); } close() {} });
  serve();
  vi.spyOn(api, "attemptLog").mockResolvedValue(page(LOG, 0, 200, "", true));
  render(<><LogViewer jobId="job" live state="running" jumpTo={null} /><LogViewer jobId="job" attempt={1} live={false} state="ended" jumpTo={null} /></>);
  await waitFor(() => expect(opened).toHaveLength(1));
  expect(opened[0]).toBe("/api/v1/jobs/job/tail?from=6");
});

test("an older snapshot says when it was last confirmed", async () => {
  vi.spyOn(api, "attemptLog").mockResolvedValue({ ...page(LOG, 0, 200, "", true), stale_as_of: 1000 });
  render(viewer({ attempt: 1 }));
  expect(await screen.findByText(/last confirmed/i)).toBeTruthy();
});

// r[verify ui.attempt-viewer]
test("historical scrolling fetches bounded windows from the selected attempt", async () => {
  const entries = Array.from({ length: 900 }, (_, i) => ({ text: `old line ${i}`, stream: "stdout", service: "" }));
  const old = vi.spyOn(api, "attemptLog").mockImplementation(async (_id, _attempt, from, count, filter) => page(entries, from, count, filter, true));
  render(viewer({ attempt: 2 }));
  await screen.findByText("900 lines");
  const scroller = document.getElementById("log-scroller-attempt-2")!;
  scroller.scrollTop = 12000;
  fireEvent.scroll(scroller);
  await screen.findByText("old line 600");
  expect(old.mock.calls.some((call) => call[1] === 2 && call[2] === 600 && call[3] === 200)).toBe(true);
  expect(old.mock.calls.every((call) => call[3] === 200)).toBe(true);
});

// r[verify ui.log-retention]
test("historical errors show the retention policy without an empty viewer", async () => {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce({ ok: false, status: 410, json: async () => ({ error: "logs expired", retention_age_s: 123 }) }));
  render(viewer({ attempt: 1 }));
  expect((await screen.findByRole("alert")).textContent).toBe("logs expired. Retention age: 123 seconds.");
  expect(screen.queryByRole("region", { name: "Attempt 1 log lines" })).toBeNull();
});

test("an expired log with no known retention age says the policy is unknown", async () => {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce({ ok: false, status: 410, json: async () => ({ error: "expired" }) }));
  render(viewer({ attempt: 1 }));
  expect((await screen.findByRole("alert")).textContent).toContain("Retention policy unknown");
});

test("retry recovers a historical viewer and keeps its resize observer", async () => {
  const observed: Element[] = [];
  let resize: ResizeObserverCallback | undefined;
  vi.stubGlobal("ResizeObserver", class { constructor(callback: ResizeObserverCallback) { resize = callback; } observe(element: Element) { observed.push(element); } disconnect() {} });
  const entries = Array.from({ length: 900 }, (_, i) => ({ text: `line ${i}`, stream: "stdout", service: "" }));
  vi.spyOn(api, "attemptLog").mockRejectedValueOnce(new Error("host unavailable")).mockImplementation(async (_id, _attempt, from, count, filter) => page(entries, from, count, filter, true));
  render(viewer({ attempt: 1 }));
  await screen.findByText("host unavailable");
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText("900 lines");
  const scroller = screen.getByRole("region", { name: "Attempt 1 log lines" });
  expect(observed).toContain(scroller);
  expect(scroller.querySelector('[data-index="60"]')).toBeNull();
  Object.defineProperty(scroller, "clientHeight", { value: 600, configurable: true });
  act(() => resize!([], {} as ResizeObserver));
  expect(scroller.querySelector('[data-index="60"]')).not.toBeNull();
});

test("retry after a later historical window fails reloads the log", async () => {
  const entries = Array.from({ length: 900 }, (_, i) => ({ text: `line ${i}`, stream: "stdout", service: "" }));
  let failed = false;
  const old = vi.spyOn(api, "attemptLog").mockImplementation(async (_id, _attempt, from, count, filter) => {
    if (from >= 400 && !failed) { failed = true; throw new Error("cache busy"); }
    return page(entries, from, count, filter, true);
  });
  render(viewer({ attempt: 1 }));
  await screen.findByText("900 lines");
  const scroller = screen.getByRole("region", { name: "Attempt 1 log lines" });
  scroller.scrollTop = 12000;
  fireEvent.scroll(scroller);
  await screen.findByText("cache busy");
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  await screen.findByText("line 600");
  expect(old.mock.calls.filter((call) => call[2] >= 400).length).toBeGreaterThan(1);
});

// r[verify ui.log-retention]
test("a missing historical log reports the API reason, not expiration", async () => {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce({ ok: false, status: 404, json: async () => ({ error: "historical log missing" }) }));
  render(viewer({ attempt: 1 }));
  expect((await screen.findByRole("alert")).textContent).toContain("historical log missing");
  expect(screen.getByRole("alert").textContent).not.toContain("expired");
});

test("an earlier attempt loads its own bounded log without current search or download", async () => {
  const historical = vi.spyOn(api, "attemptLog").mockResolvedValue(page(LOG, 0, 200, "", true));
  const current = vi.spyOn(api, "log");
  render(viewer({ attempt: 1 }));
  await screen.findByText("6 lines");
  expect(historical).toHaveBeenCalledWith("job", 1, 0, 200, "", expect.any(AbortSignal));
  expect(current).not.toHaveBeenCalled();
  expect(screen.queryByLabelText("Search the log")).toBeNull();
  expect(screen.queryByText("Raw")).toBeNull();
});

// r[verify ui.log-severity]
test("a stderr line is not red unless the line says it is an error, whatever its stream", async () => {
  serve();
  render(viewer());
  await screen.findByText("6 lines");
  expect(row("LOG:  checkpoint starting").className).not.toContain("red");
  expect(row("Compiling wrq v0.1.0").className).not.toContain("red");
  expect(row("test a ... ok").className).not.toContain("red");
  expect(row("ERROR:  relation \"x\" does not exist").className).toContain("text-red");
  expect(row("test b ... FAILED").className).toContain("text-red");
  expect(row("thread 'x' panicked at src/lib.rs:3:5").className).toContain("text-red");
});

test("the stderr filter says it is not necessarily an error", async () => {
  serve();
  render(viewer());
  await screen.findByText("6 lines");
  expect(screen.getByLabelText("stderr").closest("label")!.title).toBe("What a process wrote to stderr; not necessarily an error");
});

// r[verify ui.log-services]
test("each line names its service in a tag", async () => {
  serve();
  render(viewer());
  await screen.findByText("6 lines");
  expect(row("LOG:  checkpoint starting").querySelector("[data-service]")!.textContent).toBe("db");
  expect(row("test a ... ok").querySelector("[data-service]")!.textContent).toBe("job");
});

// r[verify ui.log-services]
test("a job with sidecars opens on its main service, counts what is hidden and shows it in one click", async () => {
  serve();
  render(viewer({ service: "job", sidecars: ["db"] }));
  await screen.findByText("4 lines");
  expect(asked[0]).toBe("&service=job");
  expect(cell("LOG:  checkpoint starting")).toBeNull();
  expect((screen.getByLabelText("Service") as HTMLSelectElement).value).toBe("job");
  fireEvent.click(screen.getByText("Show db 2 hidden"));
  await screen.findByText("6 lines");
  expect(cell("LOG:  checkpoint starting")).not.toBeNull();
  fireEvent.change(screen.getByLabelText("Service"), { target: { value: "db" } });
  await screen.findByText("2 lines");
  expect(asked.at(-1)).toBe("&service=db");
});

test("a job without sidecars has no service filter and asks for every line", async () => {
  serve();
  render(viewer({ service: "job", sidecars: [] }));
  await screen.findByText("6 lines");
  expect(screen.queryByLabelText("Service")).toBeNull();
  expect(asked[0]).toBe("");
});

// r[verify ui.log-reset]
test("a tail reset drops the cached lines of the replaced log", async () => {
  const named = (name: string) => Array.from({ length: 6 }, (_, i) => ({ text: `${name} ${i}`, stream: "stdout", service: "" }));
  let log = named("old");
  let source: { onmessage: ((m: { data: string }) => void) | null } | undefined;
  vi.stubGlobal("EventSource", class { onopen = null; onmessage = null; onerror = null; constructor() { source = this; } close() {} });
  vi.spyOn(api, "log").mockImplementation(async (_id, from, length, filter) => page(log, from, length, filter, true));
  render(viewer({ live: true, state: "running" }));
  await screen.findByText("old 3");
  await waitFor(() => expect(source).toBeDefined());
  log = named("new");
  // The batch brings only the first two lines: the rest must be fetched again, not read from the cache.
  act(() => source!.onmessage!({ data: JSON.stringify({ ...page(log, 0, 2, "", true), reset: true }) }));
  await screen.findByText("new 3");
  expect(screen.queryByText("old 3")).toBeNull();
});

test("an old log, with no services, still renders, with no tags", async () => {
  serve(false);
  render(viewer());
  await screen.findByText("6 lines");
  expect(cell("LOG:  checkpoint starting")).not.toBeNull();
  expect(document.querySelector("[data-service]")).toBeNull();
});
