// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { LogViewer } from "../src/components/LogViewer";
import { JobPage } from "../src/pages/JobPage";
import { api } from "../src/api/api";

vi.mock("@tanstack/react-query", () => ({ useQuery: () => ({ data: currentJob }) }));
let currentJob: any;
let count = 0;
let text = "old";
const tails: string[] = [];

beforeEach(() => {
  count = 1000;
  text = "old";
  tails.length = 0;
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("EventSource", class { onopen = null; onmessage = null; onerror = null; constructor(url: string) { tails.push(url); } close() {} });
  vi.spyOn(api, "log").mockImplementation(async (_id, from, length, stream) => {
    const total = stream.includes("stderr") ? 9 : count;
    const size = Math.max(0, Math.min(length, total - from));
    return { from, count: size, total, lines: Array(size).fill(text), streams: Array(size).fill("stdout"), sequences: [], reset: false, ended: false };
  });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

test("step jump waits for the merged total after filtering", async () => {
  const view = render(<LogViewer jobId="job" live={false} state="ended" jumpTo={null} />);
  await screen.findByText("1000 lines");
  fireEvent.click(screen.getByLabelText("stdout"));
  await screen.findByText("9 lines");
  view.rerender(<LogViewer jobId="job" live={false} state="ended" jumpTo={{ line: 800, serial: 1 }} />);
  await waitFor(() => expect(document.querySelector('[data-line="801"][data-hit="current"]')).not.toBeNull());
});

test.each([["queued", "ended"], ["running", "ended"], ["running", "paused"]])("refreshes final output on %s to %s", async (start, end) => {
  count = 0;
  const view = render(<LogViewer jobId="job" live={start === "running"} state={start} jumpTo={null} />);
  await screen.findByText("0 lines");
  count = 1000;
  text = "final output";
  view.rerender(<LogViewer jobId="job" live={false} state={end} jumpTo={null} />);
  await screen.findByText("1000 lines");
  expect(screen.getAllByText("final output").length).toBeGreaterThan(0);
});

test("same job id with a new attempt resets the viewer and tail cursor", async () => {
  currentJob = { id: "job", attempt_number: 1, name: "test", kind: "tla", state: "ended", outcome: "passed", source: { project: "p", worktree: "w" }, host: "h", priority: 1, elapsed_s: 1, queued_s_ago: 0, steps: [], series: [], cpus: 1, mem_gib: 1, peak_mem_gib: 0, last_output_s_ago: null };
  const view = render(<JobPage id="job" />);
  await screen.findByText("1000 lines");
  count = 100;
  text = "new attempt";
  currentJob = { ...currentJob, attempt_number: 2, state: "running" };
  view.rerender(<JobPage id="job" />);
  await screen.findByText("100 lines");
  expect(screen.getAllByText("new attempt").length).toBeGreaterThan(0);
  await waitFor(() => expect(tails.some((url) => url.includes("from=100"))).toBe(true));
});
