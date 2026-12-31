// @vitest-environment jsdom
// The comparison on a TLA job's page (#88): the estimate from earlier runs, the run selector with its not-comparable
// marks, the overlay of one metric over the levels and each chosen run at this run's level, from a fixed history.
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Comparison } from "../src/components/Comparison";
import { JobPage } from "../src/pages/JobPage";
import { api, type ComparisonAnswer, type JobDetail, type RunEntry, type RunRecord, type TlaDetail } from "../src/api/api";

vi.mock("../src/components/LogViewer", () => ({ LogViewer: () => null }));

const GIB = 1024 ** 3;
const NOW = Date.now();

/** This run: 12 levels, one per 20 s, each of 1M states, memory 1 GiB more per 4 levels, 0.5 GiB of disk per level. */
const levels: TlaDetail["levels"] = Array.from({ length: 12 }, (_, i) => [(i + 1) * 20, i + 1, 0, (i + 1) * 1_000_000, 0, 1_000_000, 1 + Math.floor(i / 4), (i + 1) * 0.5]);

const job = (state: JobDetail["state"] = "running", over: Partial<JobDetail> = {}): JobDetail =>
  ({ id: "j", name: "model", kind: "tla", state, outcome: null, source: { project: "wrq", worktree: "/w" }, elapsed_s: 240, tla: { running_s: 240, levels, progress: null, estimate_note: null, coarse: false, cap_s: 3600, probe: null, run: { id: "now", configuration: "Spec.cfg", spec_hash: "s1", config_hash: "c1" } }, ...over }) as JobDetail;

const entry = (run: string, over: Partial<RunEntry> = {}): RunEntry => ({ run, outcome: "Passed", complete: true, comparable: true, running: "5m", ended_at: new Date(NOW - 3_600_000).toISOString(), engine: "tlx", peak_memory: 4 * GIB, peak_disk: 8 * GIB, ...over });

const record = (from: number, to: number, seconds: number, coarse = false): RunRecord => ({ kind: "level", from_depth: from, to_depth: to, size: 1_000_000 * (to - from + 1), counts_known: true, running_ms: seconds * 1000, coarse, resources: { memory_current: 2 * GIB, memory_peak: null, disk_bytes: to * GIB } });

/** A: tlx, one level per 10 s. B: TLC, a record every four levels each minute. C: a changed spec, one level per 5 s. */
const SERIES: Record<string, RunRecord[]> = {
  fine: Array.from({ length: 30 }, (_, i) => record(i + 1, i + 1, (i + 1) * 10)),
  coarse: [record(1, 4, 60, true), record(5, 8, 120, true), record(9, 12, 180, true), record(13, 16, 240, true)],
  changed: Array.from({ length: 30 }, (_, i) => record(i + 1, i + 1, (i + 1) * 5)),
};
const RUNS = [entry("fine"), entry("coarse", { engine: "tlc", ended_at: new Date(NOW - 7_200_000).toISOString() }), entry("changed", { comparable: false, ended_at: new Date(NOW - 86_400_000).toISOString() }), entry("now")];

const HEAD: ComparisonAnswer = {
  text: "level 12, 4m00s (prev 2m00s, +100%), est 3m00s ±30s from 2 runs",
  comparison: { depth: 12, running_ms: 240_000, previous: { running_ms: 120_000, difference_ms: 120_000, percent: 100, coarse: false }, estimate: { state: "eta", runs: 2, eta_ms: { mid: 180_000, half: 30_000 }, peak_memory: { mid: 6 * GIB, half: GIB }, peak_disk: { mid: 20 * GIB, half: 2 * GIB }, coarse: true } },
};

let runSeries: ReturnType<typeof vi.spyOn>;
beforeEach(() => {
  vi.spyOn(api, "comparison").mockResolvedValue(HEAD);
  vi.spyOn(api, "runs").mockResolvedValue({ runs: RUNS });
  runSeries = vi.spyOn(api, "runSeries").mockImplementation(async (run) => ({ run, series: SERIES[run] ?? [] }));
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const shown = (j: JobDetail) => render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}><Comparison job={j} /></QueryClientProvider>);
const lines = (container: HTMLElement) => [...container.querySelectorAll("polyline")].map((l) => l.getAttribute("data-line"));
const checkbox = (run: string) => screen.getByLabelText(`compare with run ${run}`) as HTMLInputElement;

test("the_headline_is_the_cli_line_with_the_peaks_the_estimate_expects_and_the_runs_it_rests_on", async () => {
  shown(job());
  const estimate = await screen.findByLabelText("history estimate");
  expect(estimate.textContent).toContain("level 12, 4m00s (prev 2m00s, +100%), est 3m00s ±30s from 2 runs");
  expect(estimate.textContent).toContain("Peak memory 6 GiB ±1 GiB");
  expect(estimate.textContent).toContain("Peak disk 20 GiB ±2 GiB");
  expect(estimate.textContent).toContain("Rests on 2 runs");
  expect(estimate.textContent).toContain("coarse");
});

test("the_selector_lists_the_other_runs_with_totals_and_marks_the_not_comparable_one_unchecked", async () => {
  shown(job());
  await screen.findByLabelText("history estimate");
  expect(screen.queryByLabelText("compare with run now")).toBeNull(); // this run is not its own comparison
  expect(checkbox("fine").checked).toBe(true);
  expect(checkbox("coarse").checked).toBe(true);
  expect(checkbox("changed").checked).toBe(false);
  const changed = document.querySelector("[data-run='changed']")!;
  expect(changed.textContent).toContain("not comparable");
  expect(document.querySelector("[data-run='fine']")!.textContent).not.toContain("not comparable");
  const fine = document.querySelector("[data-run='fine']")!.textContent!;
  expect(fine).toContain("passed");
  expect(fine).toContain("5m");
  expect(fine).toContain("4 GiB");
  expect(fine).toContain("8 GiB");
  // The list is asked for with this run's own hashes, so "comparable" is judged against it.
  expect(api.runs).toHaveBeenCalledWith(expect.stringContaining("spec=s1"));
  expect(api.runs).toHaveBeenCalledWith(expect.stringContaining("config=c1"));
  expect(api.runs).toHaveBeenCalledWith(expect.stringContaining("configuration=Spec.cfg"));
});

test("each_chosen_run_is_set_against_this_run_at_its_level_with_the_difference_and_ratio", async () => {
  shown(job());
  const fine = await waitFor(() => {
    const row = document.querySelector("[data-row='fine']")!;
    expect(row.textContent).toContain("2m00s");
    return row;
  });
  // Level 12: this run 4m00s; the tlx run 2m00s (+2m00s, ×2.00); the TLC run's record for levels 9 to 12, 3m00s.
  expect(fine.textContent).toContain("+2m00s");
  expect(fine.textContent).toContain("×2.00");
  expect(fine.textContent).toContain("1.0M"); // its level size
  expect(fine.textContent).not.toContain("≈");
  expect(fine.textContent).toContain("12 GiB"); // its disk at level 12
  const coarse = document.querySelector("[data-row='coarse']")!.textContent!;
  expect(coarse).toContain("3m00s");
  expect(coarse).toContain("+1m00s");
  expect(coarse).toContain("×1.33");
  expect(coarse).toContain("≈1.0M"); // a record of four levels holds their four millions: one million a level, on average
  const own = document.querySelector("[data-row='this run']")!.textContent!;
  expect(own).toContain("4m00s");
  expect(own).toContain("3 GiB"); // memory at level 12
});

test("the_overlay_draws_this_run_and_the_chosen_ones_with_the_coarser_as_steps_and_says_so", async () => {
  const { container } = shown(job());
  await waitFor(() => expect(lines(container)).toEqual(["this run", "fine", "coarse"]));
  const get = (name: string) => container.querySelector(`polyline[data-line='${name}']`)!;
  expect(get("this run").getAttribute("data-steps")).toBe("false");
  expect(get("fine").getAttribute("data-steps")).toBe("false");
  expect(get("coarse").getAttribute("data-steps")).toBe("true");
  // 30 points for the tlx run; the TLC run has a start and an end for each of its four records, no invented ones.
  expect(get("fine").getAttribute("points")!.split(" ")).toHaveLength(30);
  expect(get("coarse").getAttribute("points")!.split(" ")).toHaveLength(8);
  expect(screen.getByText(/drawn as steps/i)).toBeTruthy();
  expect(container.querySelector("figure")!.getAttribute("data-metric")).toBe("seconds");
  fireEvent.click(screen.getByRole("button", { name: "Memory" }));
  expect(container.querySelector("figure")!.getAttribute("data-metric")).toBe("memory");
  expect(screen.getByRole("button", { name: "Memory" }).getAttribute("aria-pressed")).toBe("true");
});

test("a_run_can_be_added_even_when_not_comparable_and_taken_away", async () => {
  const { container } = shown(job());
  await waitFor(() => expect(lines(container)).toContain("coarse"));
  expect(runSeries).not.toHaveBeenCalledWith("changed");
  fireEvent.click(checkbox("changed"));
  await waitFor(() => expect(lines(container)).toContain("changed"));
  expect(container.querySelector("polyline[data-line='changed']")!.getAttribute("stroke-dasharray")).toBeTruthy(); // marked as not comparable
  fireEvent.click(checkbox("fine"));
  await waitFor(() => expect(lines(container)).not.toContain("fine"));
  expect(document.querySelector("[data-row='fine']")).toBeNull();
});

test("no_comparable_complete_run_says_there_is_no_estimate_and_shows_nothing_else_of_it", async () => {
  vi.mocked(api.comparison).mockResolvedValue({ text: "no estimate: no comparable complete run to estimate from", comparison: { depth: 12, running_ms: 240_000, previous: null, estimate: { state: "withheld", reason: "no_comparable_run" } } });
  vi.mocked(api.runs).mockResolvedValue({ runs: [entry("changed", { comparable: false }), entry("now")] });
  shown(job());
  const estimate = await screen.findByLabelText("history estimate");
  expect(estimate.textContent).toBe("no estimate: no comparable complete run to estimate from");
  expect(checkbox("changed").checked).toBe(false);
});

test("no_earlier_run_at_all_says_so", async () => {
  vi.mocked(api.runs).mockResolvedValue({ runs: [entry("now")] });
  vi.mocked(api.comparison).mockResolvedValue({ text: null, comparison: null });
  const { container } = shown(job());
  expect(await screen.findByText("No earlier run of this configuration.")).toBeTruthy();
  expect(screen.getByText(/has not reached a level/)).toBeTruthy();
  expect(container.querySelector("svg")).toBeNull();
});

test("a_series_retention_dropped_is_marked_not_drawn", async () => {
  runSeries.mockImplementation(async (run: string) => {
    if (run === "fine") throw new Error("no series");
    return { run, series: SERIES[run] ?? [] };
  });
  const { container } = shown(job());
  await waitFor(() => expect(document.querySelector("[data-run='fine']")!.textContent).toContain("series dropped by retention"));
  expect(lines(container)).toEqual(["this run", "coarse"]);
});

test("a_finished_job_has_no_live_estimate_but_still_compares_and_an_older_coordinator_shows_nothing", async () => {
  const { container } = shown(job("ended"));
  await waitFor(() => expect(lines(container)).toContain("fine"));
  expect(api.comparison).not.toHaveBeenCalled();
  expect(screen.queryByLabelText("history estimate")).toBeNull();
  cleanup();
  const old = job();
  delete old.tla!.run;
  const { container: empty } = shown(old);
  expect(empty.textContent).toBe("");
  expect(api.runs).toHaveBeenCalledTimes(1); // the finished job's, not the older coordinator's
  expect(within(document.body).queryByLabelText("comparison")).toBeNull();
});

test("the_job_page_puts_the_comparison_in_the_progress_panels_slot", async () => {
  vi.spyOn(api, "job").mockResolvedValue({ ...job(), attempt_number: 1, steps: [], series: [], last_output_s_ago: null, peak_mem_gib: 0 } as JobDetail);
  const { container } = render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}><JobPage id="j" /></QueryClientProvider>);
  const estimate = await screen.findByLabelText("history estimate");
  expect(container.querySelector("[data-slot='comparison']")!.contains(estimate)).toBe(true);
});
