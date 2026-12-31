// @vitest-environment jsdom
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { JobPage } from "../src/pages/JobPage";
import type { JobDetail, Step } from "../src/api/api";

vi.mock("@tanstack/react-query", () => ({ useQuery: () => ({ data: currentJob, dataUpdatedAt: NOW }) }));
vi.mock("../src/components/LogViewer", () => ({ LogViewer: () => null }));
let currentJob: JobDetail;
const NOW = Date.parse("2026-11-18T12:00:00Z");

const step = (over: Partial<Step>): Step => ({ depth: 0, name: "step", state: "passed", started_s: 0, duration_s: 10, line: null, ...over });
const page = (state: JobDetail["state"], steps: Step[]) =>
  ({ id: "job", attempt_number: 1, name: "ci", kind: "container", state, outcome: null, source: { project: "p", worktree: "w" }, host: "h", priority: 1, elapsed_s: 200, queued_s_ago: 0, steps, series: [], cpus: 1, mem_gib: 1, peak_mem_gib: 0, last_output_s_ago: null }) as unknown as JobDetail;

beforeEach(() => vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"], now: NOW }));
afterEach(() => { cleanup(); vi.useRealTimers(); });

/** The time cell, bar and tooltip of the step named `name`. */
const row = (container: HTMLElement, name: string) => {
  const li = [...container.querySelectorAll("li.step")].find((el) => el.querySelector("button")?.textContent === name)!;
  const cell = li.querySelector("span")!;
  const bar = li.querySelector<HTMLElement>("div > div")!;
  return { text: cell.textContent, title: cell.getAttribute("title"), cls: cell.className, width: parseFloat(bar.style.width) };
};

const steps = [
  step({ name: "lab", depth: 0, state: "running", started_s: 20, duration_s: null }),
  step({ name: "tests", depth: 1, state: "running", started_s: 40, duration_s: null }),
  step({ name: "build", state: "passed", started_s: 0, duration_s: 20 }),
  step({ name: "deploy", state: "pending", started_s: 200, duration_s: null }),
];

test("job detail labels cleanup even if the attempt never had a CPU reading", () => {
  currentJob = { ...page("stopping", []), cleaning_up: true };
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("cleaning up");
  expect(container.textContent).toContain("attempt ended");
  expect(container.textContent).not.toContain("no reading");
});

test("job detail marks retained CPU and memory as last samples during cleanup", () => {
  currentJob = { ...page("stopping", []), cleaning_up: true, series: [{ t: 190, cpu: 0.5, mem_gib: 0.25 }] };
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("CPU (last sample)");
  expect(container.textContent).toContain("Memory (last sample)");
  expect(container.textContent).not.toContain("no reading");
});

test("profile live CPU expires when its last sample becomes stale", () => {
  currentJob = { ...page("running", []), elapsed_s: 200, series: [{ t: 199, cpu: 1.5, mem_gib: 1 }], usage_profile: {
    steps: [{ elapsed_s: 0, cpu: 1, attempts: 3 }], attempts_used: 3, coverage: "complete", missing_attempts: [], partial_attempts: [], reason: null,
    position: { elapsed_s: 200, cpu_now: 1, expected_mean: 1, expected_max: 1 }, own_steps: null,
  } } as JobDetail;
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("live CPU 1.5 CPUs");
  act(() => { vi.advanceTimersByTime(6000); });
  expect(container.textContent).toContain("live CPU unavailable");
  expect(container.querySelector('svg[aria-label^="CPU usage profile"] circle')).toBeNull();
});

test("earlier attempts have labelled on-demand log sections", () => {
  currentJob = { ...page("running", []), attempt_number: 2, attempts: [
    { attempt: 0, ran_s: 30, started_at: "1970-01-01T00:00:01.000Z", ended_at: "1970-01-01T00:00:31.000Z", waited_s: 20 },
    { attempt: 1, ran_s: 40, started_at: null, ended_at: "1970-01-01T00:01:31.000Z", waited_s: 10 },
  ] } as JobDetail;
  const { container } = render(<JobPage id="job" />);
  const sections = container.querySelectorAll("details");
  expect(sections).toHaveLength(2);
  expect(sections[0]!.textContent).toContain("Attempt 1");
  expect(sections[0]!.textContent).toContain("30s");
  expect(sections[1]!.textContent).toContain("Attempt 2");
  expect(sections[1]!.textContent).toContain("unknown");
});

test("a_job_with_three_attempts_shows_attempt_running_and_total", () => {
  currentJob = { ...page("running", []), elapsed_s: 10, attempt_number: 2, attempt_started_at: new Date(NOW - 10000).toISOString(), attempts: [
    { attempt: 0, ran_s: 30, started_at: "1970-01-01T00:00:01.000Z", ended_at: "1970-01-01T00:00:31.000Z", waited_s: 20 },
    { attempt: 1, ran_s: 40, started_at: "1970-01-01T00:00:51.000Z", ended_at: "1970-01-01T00:01:31.000Z", waited_s: 10 },
  ] } as JobDetail;
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("attempt 3, running 10s (total 1m20s)");
  act(() => { vi.advanceTimersByTime(1000); });
  expect(container.textContent).toContain("attempt 3, running 11s (total 1m21s)");
});

test("attempt timing uses the server elapsed time despite browser clock skew", () => {
  currentJob = { ...page("running", []), elapsed_s: 10, attempt_number: 1, attempt_started_at: new Date(NOW - 3600000).toISOString(), attempts: [
    { attempt: 0, ran_s: 30, started_at: null, ended_at: null, waited_s: 20 },
  ] };
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("attempt 2, running 10s (total 40s)");
  act(() => { vi.advanceTimersByTime(1000); });
  expect(container.textContent).toContain("attempt 2, running 11s (total 41s)");
});

test("a_wait_between_attempts_is_its_own_row_and_not_running_time", () => {
  currentJob = { ...page("running", []), elapsed_s: 10, attempt_number: 2, attempt_started_at: new Date(NOW - 10000).toISOString(), attempts: [
    { attempt: 0, ran_s: 30, started_at: "1970-01-01T00:00:01.000Z", ended_at: "1970-01-01T00:00:31.000Z", waited_s: 20 },
    { attempt: 1, ran_s: 40, started_at: "1970-01-01T00:00:51.000Z", ended_at: "1970-01-01T00:01:31.000Z", waited_s: 10 },
  ] } as JobDetail;
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("Wait after attempt 120s");
  expect(container.textContent).toContain("Wait after attempt 210s");
  expect(container.textContent).toContain("attempt 3, running 10s (total 1m20s)");
});

test("a_single_attempt_job_page_is_unchanged", () => {
  currentJob = { ...page("running", []), attempt_number: 0, attempts: [], attempt_started_at: new Date(NOW - 10000).toISOString() };
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).not.toContain("attempt 1, running");
  expect(container.textContent).not.toContain("Wait after attempt");
  expect(container.textContent).toContain("Elapsed3m20s");
});

test("unknown_times_show_as_unknown_never_zero", () => {
  currentJob = { ...page("paused", []), attempt_number: 2, attempt_started_at: null, attempts: [
    { attempt: 0, ran_s: 30, started_at: null, ended_at: null, waited_s: null },
  ] } as JobDetail;
  const { container } = render(<JobPage id="job" />);
  expect(container.textContent).toContain("attempt 3, running unknown (total unknown)");
  expect(container.textContent).toContain("Wait after attempt 1unknown");
  expect(container.textContent).toContain("Wait after attempt 2unknown");
});

test("queued and paused attempts keep their own running time", () => {
  const attempts = [
    { attempt: 0, ran_s: 30, started_at: "1970-01-01T00:00:01.000Z", ended_at: "1970-01-01T00:00:31.000Z", waited_s: 20 },
    { attempt: 1, ran_s: 40, started_at: "1970-01-01T00:00:51.000Z", ended_at: "1970-01-01T00:01:31.000Z", waited_s: null },
  ];
  currentJob = { ...page("queued", []), attempt_number: 2, attempts, attempt_started_at: null };
  const view = render(<JobPage id="job" />);
  expect(view.container.textContent).toContain("attempt 3, running 0s (total 1m10s)");
  currentJob = { ...currentJob, state: "paused", attempt_number: 1 };
  view.rerender(<JobPage id="job" />);
  expect(view.container.textContent).toContain("attempt 2, running 40s (total 1m10s)");
  act(() => { vi.advanceTimersByTime(5000); });
  expect(view.container.textContent).toContain("attempt 2, running 40s (total 1m10s)");
});

test("a running step shows its elapsed time, not the word running, and a group too", () => {
  currentJob = page("running", steps);
  const { container } = render(<JobPage id="job" />);
  // The attempt is 200 s old: lab began at 20 s, tests at 40 s.
  expect(row(container, "lab").text).toBe("3m00s");
  expect(row(container, "tests").text).toBe("2m40s");
  expect(row(container, "tests").title).toBe("running");
  expect(row(container, "tests").cls).toContain("text-sky-");
  expect(container.querySelector("#steps")!.textContent).not.toContain("running");
});

test("the elapsed time advances a second after a tick, and the bar grows with the shared scale", () => {
  currentJob = page("running", steps);
  const { container } = render(<JobPage id="job" />);
  const before = row(container, "tests").width;
  act(() => { vi.advanceTimersByTime(1000); });
  expect(row(container, "tests").text).toBe("2m41s");
  expect(row(container, "lab").text).toBe("3m01s");
  // 160 s of 200 s, then 161 s of 201 s: the running bar reaches for the right edge.
  expect(before).toBeCloseTo(80, 5);
  expect(row(container, "tests").width).toBeCloseTo((161 / 201) * 100, 5);
  expect(row(container, "tests").width).toBeGreaterThan(before);
});

test("a finished step is unchanged by a tick and a pending step shows a dash", () => {
  currentJob = page("running", steps);
  const { container } = render(<JobPage id="job" />);
  expect(row(container, "build").text).toBe("20s");
  expect(row(container, "build").title).toBe("passed");
  expect(row(container, "deploy").text).toBe("–");
  act(() => { vi.advanceTimersByTime(5000); });
  expect(row(container, "build").text).toBe("20s");
  expect(row(container, "deploy").text).toBe("–");
});

test("a job that is not live stands still", () => {
  currentJob = page("ended", [step({ name: "tests", state: "running", started_s: 40, duration_s: null })]);
  const { container } = render(<JobPage id="job" />);
  act(() => { vi.advanceTimersByTime(5000); });
  expect(row(container, "tests").text).toBe("2m40s");
});
