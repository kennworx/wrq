// @vitest-environment jsdom
// The Rate card of a TLA or Quint job page: tlcq's rate charts, from the level series, in the place of Steps.
import { afterEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { JobPage } from "../src/pages/JobPage";
import { RateCard, perMinute } from "../src/components/RateCharts";
import type { JobDetail, TlaDetail } from "../src/api/api";

vi.mock("@tanstack/react-query", () => ({ useQuery: () => ({ data: currentJob, dataUpdatedAt: 0 }) }));
vi.mock("../src/components/LogViewer", () => ({ LogViewer: () => null }));
let currentJob: JobDetail;

afterEach(cleanup);

/** [running_s, depth, generated, distinct, queue]: one level a minute, then a half-minute one; the queue grows, then drains. */
const levels: TlaDetail["levels"] = [
  [60, 1, 6_000_000, 1_200_000, 1_000_000],
  [120, 2, 18_000_000, 4_200_000, 1_500_000],
  [180, 3, 24_000_000, 5_400_000, 1_100_000],
  [210, 4, 27_000_000, 6_300_000, 800_000],
];

const tla = (over: Partial<TlaDetail> = {}): TlaDetail => ({ running_s: 210, levels, progress: null, estimate_note: null, coarse: false, cap_s: 3600, probe: null, ...over });
const chart = (container: HTMLElement, label: string) => container.querySelector<HTMLElement>(`figure[data-chart='${label}']`)!;
const ys = (figure: HTMLElement) => (figure.querySelector("polyline")!.getAttribute("points") ?? "").split(" ").map((p) => Number(p.split(",")[1]));

test("per_minute_is_the_difference_of_totals_over_the_difference_of_minutes", () => {
  // The last pair is 30 s apart: its differences count double.
  expect(perMinute(levels)).toEqual([
    [2, 12_000_000, 3_000_000, 500_000],
    [3, 6_000_000, 1_200_000, -400_000],
    [3.5, 6_000_000, 1_800_000, -600_000],
  ]);
  expect(perMinute(levels.slice(0, 1))).toEqual([]);
});

test("three_charts_with_their_latest_value_and_a_header_of_current_rates", () => {
  const { container } = render(<RateCard tla={tla()} />);
  expect(container.querySelectorAll("figure[data-chart]")).toHaveLength(3);
  expect(within(chart(container, "generated")).getByText("Generated")).toBeTruthy();
  expect(within(chart(container, "queue growth")).getByText("Queue growth")).toBeTruthy();
  // Last pair: 30 s apart, +3M generated, +0.9M distinct, −0.3M queue: 6M, 1.8M and −600k a minute.
  expect(chart(container, "generated").querySelector("[data-latest]")!.textContent).toBe("6.0M");
  expect(chart(container, "distinct").querySelector("[data-latest]")!.textContent).toBe("1.8M");
  expect(chart(container, "queue growth").querySelector("[data-latest]")!.textContent).toBe("−600.0k");
  expect(screen.getByLabelText("current rates").textContent).toBe("6.0M generated · 1.8M distinct · −600.0k queue growth /min");
  // min and max under the axis
  expect(chart(container, "generated").querySelector("[data-max]")!.textContent).toBe("max 12.0M");
  expect(chart(container, "queue growth").querySelector("[data-min]")!.textContent).toBe("min −600.0k");
  expect(chart(container, "queue growth").querySelector("[data-max]")!.textContent).toBe("max +500.0k");
});

test("a_draining_queue_goes_below_the_dashed_zero_line_and_an_unsigned_chart_has_none", () => {
  const { container } = render(<RateCard tla={tla()} />);
  const queue = chart(container, "queue growth");
  const zero = Number(queue.querySelector("[data-zero]")!.getAttribute("y1"));
  const line = ys(queue);
  expect(line[0]!).toBeLessThan(zero); // growing: above
  expect(line[line.length - 1]!).toBeGreaterThan(zero); // draining: below (SVG y grows downward)
  expect(chart(container, "generated").querySelector("[data-zero]")).toBeNull();
});

test("hover_shares_the_crosshair_and_shows_the_tooltip", () => {
  const { container } = render(<RateCard tla={tla()} />);
  const generated = chart(container, "generated");
  const svg = generated.querySelector("svg")!;
  svg.getBoundingClientRect = () => ({ left: 0, width: 100, top: 0, height: 100, right: 100, bottom: 100, x: 0, y: 0, toJSON: () => ({}) });
  expect(container.querySelector("[role='tooltip']")).toBeNull();
  fireEvent.mouseMove(svg, { clientX: 0 });
  expect(within(generated).getByRole("tooltip").textContent).toBe("+12.0M generated /min at 2m00s");
  // The other charts follow the same point.
  expect(within(chart(container, "queue growth")).getByRole("tooltip").textContent).toBe("+500.0k queue growth /min at 2m00s");
  expect(chart(container, "distinct").querySelector("[data-latest]")!.textContent).toBe("3.0M");
  fireEvent.mouseLeave(svg);
  expect(container.querySelector("[role='tooltip']")).toBeNull();
});

// r[verify ui.model-progress]
test("a_resumed_job_marks_each_resume_on_one_continuous_chart", () => {
  const { container } = render(<RateCard tla={tla({ resumes: [150, 9999] })} />);
  // One marker a chart; the one past the series is left out. The line stays one polyline over all points.
  expect(container.querySelectorAll("line[data-marker='resume']")).toHaveLength(3);
  expect(chart(container, "generated").querySelectorAll("polyline")).toHaveLength(1);
  expect(ys(chart(container, "generated"))).toHaveLength(3);
  cleanup();
  expect(render(<RateCard tla={tla()} />).container.querySelector("[data-marker]")).toBeNull();
});

test("fewer_than_two_levels_say_when_the_rate_appears", () => {
  render(<RateCard tla={tla({ levels: levels.slice(0, 1) })} />);
  expect(screen.getByText("Rate appears after the second level (about 10 s)")).toBeTruthy();
  expect(document.querySelector("figure")).toBeNull();
  cleanup();
  render(<RateCard tla={tla({ levels: [], coarse: true })} />);
  expect(screen.getByText("Rate appears after the second level (about 60 s)")).toBeTruthy();
});

const page = (kind: JobDetail["kind"], extra: Partial<JobDetail>) =>
  ({ id: "job", attempt_number: 1, name: "m", kind, state: "running", outcome: null, source: { project: "p", worktree: "w" }, host: "h", priority: 1, elapsed_s: 100, queued_s_ago: 0, steps: [], series: [], cpus: 1, mem_gib: 1, peak_mem_gib: 0, last_output_s_ago: null, ...extra }) as unknown as JobDetail;

test("a_tla_or_quint_page_shows_rate_in_place_of_steps_and_a_container_job_keeps_steps", () => {
  for (const kind of ["tla", "quint"] as const) {
    currentJob = page(kind, { tla: tla() });
    render(<JobPage id="job" />);
    expect(screen.getByLabelText("Rate")).toBeTruthy();
    expect(screen.queryByLabelText("Steps")).toBeNull();
    expect(screen.queryByText("No steps reported.")).toBeNull();
    cleanup();
  }
  currentJob = page("container", {});
  render(<JobPage id="job" />);
  expect(screen.getByLabelText("Steps")).toBeTruthy();
  expect(screen.queryByLabelText("Rate")).toBeNull();
});
