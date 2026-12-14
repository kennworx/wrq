// @vitest-environment jsdom
import { afterEach, expect, test } from "vite-plus/test";
import { cleanup, render, screen, within } from "@testing-library/react";
import { TlaPanel } from "../src/components/TlaPanel";
import type { JobDetail, TlaDetail } from "../src/api/api";

afterEach(cleanup);

const levels = (n: number): TlaDetail["levels"] => Array.from({ length: n }, (_, i) => [(i + 1) * 20, i + 1, (i + 1) * 5_600_000, (i + 1) * 1_000_000 + 400_000, 1_000_000 - i * 50_000]);

const tla = (over: Partial<TlaDetail> = {}): TlaDetail => ({
  running_s: 240,
  levels: levels(12),
  progress: { depth: 12, generated: 49_600_000, distinct: 12_400_000, queue: 400_000, estimate: { state: "eta", eta_ms: 180_000, confidence: "firm" } },
  estimate_note: null,
  coarse: false,
  cap_s: 300,
  probe: null,
  ...over,
});

const job = (over: Partial<JobDetail> = {}, panel: Partial<TlaDetail> = {}) =>
  ({ id: "j", name: "model", kind: "tla", state: "running", outcome: null, size: "small", elapsed_s: 240, tla: tla(panel), ...over }) as JobDetail;

const points = (container: HTMLElement) => (container.querySelector("polyline[data-series='distinct']")?.getAttribute("points") ?? "").split(" ").filter(Boolean).length;

test("the_panel_shows_counters_curve_and_eta", () => {
  const { container } = render(<TlaPanel job={job()} />);
  const counters = screen.getByLabelText("counters");
  expect(within(counters).getByText("12.4M")).toBeTruthy(); // distinct
  expect(within(counters).getByText("49.6M")).toBeTruthy(); // generated
  expect(within(counters).getByText("400.0k")).toBeTruthy(); // queue
  expect(within(counters).getByText("12")).toBeTruthy(); // depth
  expect(screen.getByLabelText("estimate").textContent).toContain("3m00s");
  expect(screen.getByLabelText("estimate").textContent).not.toContain("coarse");
  expect(screen.getByLabelText("size").textContent).toMatch(/small.*cap 5m00s/);
  expect(container.querySelector("svg[role='img']")).not.toBeNull();
  expect(points(container)).toBe(12);
  expect(screen.queryByText(/coarse/i)).toBeNull();
  // The slot #88 fills: present and empty.
  expect(container.querySelector("[data-slot='comparison']")).not.toBeNull();
});

test("the_checker_line_only_names_an_explicit_automatic_symmetry_opt_out", () => {
  const { rerender } = render(<TlaPanel job={job({}, { autosymmetry: false })} />);
  expect(screen.getByText("tlx · automatic symmetry off")).toBeTruthy();
  expect(screen.getByText("Checker")).toBeTruthy();
  rerender(<TlaPanel job={job()} />);
  expect(screen.queryByText("Checker")).toBeNull();
  expect(screen.queryByText(/automatic symmetry off/)).toBeNull();
});

test("the_panel_names_enforced_and_size_caps_when_different", () => {
  render(<TlaPanel job={job({ cap_s: 300, enforced_cap_s: 3600 } as Partial<JobDetail>)} />);
  expect(screen.getByLabelText("size").textContent).toContain("cap 1h00m (size small: 5m00s)");
  cleanup();
  render(<TlaPanel job={job({ cap_s: 300 } as Partial<JobDetail>)} />);
  expect(screen.getByLabelText("size").textContent).not.toContain("size small:");
});

test("the_panel_shows_the_disk_against_its_cap_only_when_the_size_has_one", () => {
  render(<TlaPanel job={job({}, { disk_gib: 12.3, disk_cap_gib: 60 })} />);
  expect(screen.getByLabelText("disk").textContent).toMatch(/12\.3 GiB.*cap 60\.0 GiB/);
  cleanup();
  render(<TlaPanel job={job({}, { disk_gib: null, disk_cap_gib: null })} />);
  expect(screen.queryByLabelText("disk")).toBeNull();
});

test("the_panel_shows_a_withheld_estimate_and_the_probe_at_a_pause", () => {
  render(<TlaPanel job={job({ state: "paused" }, { progress: { depth: 3, generated: 9, distinct: 5, queue: 4, estimate: { state: "withheld", reason: "queue_growing" } }, estimate_note: "no honest estimate: the queue is still growing", probe: { queue_percent: 45, growth_percent: 12, expanding: true } })} />);
  expect(screen.getByLabelText("estimate").textContent).toContain("the queue is still growing");
  expect(screen.getByLabelText("probe").textContent).toContain("queue 45% of distinct states");
  expect(screen.getByLabelText("probe").textContent).toContain("more time likely needed");
});

test("the_size_bar_follows_running_time_across_a_resume", () => {
  // Paused at 300 s, resumed 7 s ago on a 2 h cap: this attempt's elapsed time is 7 s, the run's 307 s.
  const { container } = render(<TlaPanel job={job({ elapsed_s: 7 }, { running_s: 307, cap_s: 7200, levels: levels(20).map((r) => [r[0] + 300, ...r.slice(1)] as TlaDetail["levels"][number]) })} />);
  expect(screen.getByLabelText("size").textContent).toContain("5m07s running");
  expect(screen.getByLabelText("size").textContent).not.toContain("7s elapsed");
  expect(Number(container.querySelector("[data-used]")?.getAttribute("data-used"))).toBeCloseTo(307 / 7200, 5);
});

test("the_panel_says_when_the_probe_is_unavailable_and_hides_it_while_running", () => {
  render(<TlaPanel job={job({ state: "paused" })} />);
  expect(screen.getByText("Probe unavailable.")).toBeTruthy();
  cleanup();
  render(<TlaPanel job={job({}, { probe: { queue_percent: 1, growth_percent: null, expanding: false } })} />);
  expect(screen.queryByLabelText("probe")).toBeNull();
});

test("the_panel_marks_tlc_resolution_as_coarse", () => {
  const { container } = render(<TlaPanel job={job({}, { coarse: true, progress: { depth: 12, generated: 1, distinct: 2, queue: 1, estimate: { state: "eta", eta_ms: 540_000, confidence: "coarse" } } })} />);
  expect(screen.getByLabelText("resolution").textContent).toMatch(/coarse/i);
  expect(screen.getByLabelText("estimate").textContent).toContain("coarse");
  expect(container.querySelector("[data-coarse='true']")).not.toBeNull();
});

test("the_panel_handles_no_series_and_a_long_series", () => {
  const empty = render(<TlaPanel job={job({}, { levels: [], progress: null, cap_s: 300 })} />);
  expect(screen.getByText(/no levels yet/i)).toBeTruthy();
  expect(screen.queryByLabelText("resolution")).toBeNull(); // no level, nothing to say about resolution
  expect(empty.container.querySelector("polyline")).toBeNull();
  expect(screen.getByLabelText("size").textContent).toContain("cap 5m00s");
  cleanup();

  const started = performance.now();
  const long = render(<TlaPanel job={job({}, { levels: levels(20_000) })} />);
  expect(performance.now() - started).toBeLessThan(2000);
  // The curve is thinned to a few hundred points, the last level kept.
  expect(points(long.container)).toBeLessThanOrEqual(400);
  expect(points(long.container)).toBeGreaterThan(50);
  expect(long.container.querySelectorAll("*").length).toBeLessThan(200);
});
