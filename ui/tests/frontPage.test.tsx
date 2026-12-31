// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Front } from "../src/pages/Front";
import { api, type Host, type Job, type JobDetail } from "../src/api/api";

const job = (over: Partial<Job>): Job => ({
  id: "j", name: "check", kind: "container", state: "running", outcome: null, priority: over.kind && over.kind !== "container" ? 50 : 100, source: { project: "wrq", worktree: "/w/one" }, host: "host",
  cpus: 2, cpu_ids: [], mem_gib: 1, queued_s_ago: 0, elapsed_s: 0, position: null, lines: 0, live: true, note: null, hold: null, pause_requested: false, ...over,
});

const RUNNING_CONTAINER = job({ id: "run-c", name: "tests", cpus: 2, cpu_ids: [4, 5], elapsed_s: 125, mem_gib: 1.5, cpu_series: [{ t: 1, cpu: 0.5 }, { t: 40, cpu: 2.3 }, { t: 120, cpu: 1.7 }] });
const RUNNING_TLA = job({ id: "run-t0123456789abcdef", name: "model", kind: "tla", spec: "Demo", size: "small", cpus: 4, cpu_ids: [0, 1, 2, 3], elapsed_s: 300, mem_gib: 8 });
const FROZEN = job({ id: "froz", name: "slow", kind: "tla", state: "frozen" });
const QUEUED = job({ id: "queu", name: "later", state: "queued", position: 1, queued_s_ago: 185 });
const HELD = job({ id: "held", name: "parked", kind: "tla", state: "held", position: 2, hold: "wait for the fix", size: "medium", spec: "Big" });
const PAUSED = job({ id: "paus", name: "stopped", kind: "tla", state: "paused", elapsed_s: 90 });
const ENDED = job({ id: "done", name: "old", state: "ended", outcome: "failed", live: false, elapsed_s: 30 });
const FIXTURE = [ENDED, QUEUED, HELD, FROZEN, PAUSED, RUNNING_TLA, RUNNING_CONTAINER];
const HOSTS = [{ host: "host", waiting: [{ id: "queu", waiting_for: "memory" }, { id: "held", waiting_for: null }] }] as unknown as Host[];

/** 12.4M distinct states two minutes in, so 6.2M a minute over the whole window. */
const TLA_DETAIL = {
  ...RUNNING_TLA,
  size: "small",
  tla: {
    running_s: 600,
    cap_s: 3600,
    levels: [[0, 1, 1, 0, 0], [60, 5, 2, 6_000_000, 10], [120, 9, 3, 12_400_000, 20]],
    progress: { depth: 9, generated: 30_000_000, distinct: 12_400_000, queue: 20, estimate: { state: "eta", eta_ms: 540_000, confidence: "firm" } },
    estimate_note: null,
    coarse: false,
    probe: null,
  },
} as unknown as JobDetail;

beforeEach(() => {
  vi.spyOn(api, "job").mockImplementation(async (id) => {
    if (id !== RUNNING_TLA.id) throw new Error(`unexpected detail ${id}`);
    return TLA_DETAIL;
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});


const TLA = RUNNING_TLA.id;
const front = (jobs: Job[]) => (
  <QueryClientProvider client={new QueryClient()}>
    <Front jobs={jobs} hosts={HOSTS} pending={false} onChanged={() => {}} />
  </QueryClientProvider>
);
/** The ids of the jobs the Running card lists, in its order. */
const running = () => [...screen.getByRole("region", { name: "Running" }).querySelectorAll("[data-job]")].map((row) => row.getAttribute("data-job"));
const row = (id: string) => screen.getByRole("region", { name: "Running" }).querySelector(`[data-job="${id}"]`) as HTMLElement;

test("running_holds_only_running_and_stopping_jobs_with_its_count", () => {
  render(front([...FIXTURE, job({ id: "stp", state: "stopping" })]));
  expect(running()).toEqual(["run-c", TLA, "stp"]);
  expect(within(screen.getByRole("region", { name: "Running" })).getByText("3")).toBeTruthy();
});

test("an_ended_job_is_in_no_card", () => {
  render(front(FIXTURE));
  expect(document.querySelectorAll("[data-job]").length).toBe(FIXTURE.length - 1);
  expect(document.querySelector('[data-job="done"]')).toBeNull();
});

test("nothing_running_is_said_in_a_card_that_keeps_its_height", () => {
  render(front([QUEUED, ENDED]));
  const card = screen.getByRole("region", { name: "Running" });
  expect(within(card).getByText("Nothing is running")).toBeTruthy();
  expect(within(card).getByText("Nothing is running").className).toContain("py-10");
  expect(within(card).getByText("0")).toBeTruthy();
});

test("the_job_cell_has_the_title_short_path_id_tooltip_and_badges", () => {
  render(front(FIXTURE));
  const tla = row(TLA);
  expect(within(tla).getByText("model")).toBeTruthy();
  expect(within(tla).getByText("wrq")).toBeTruthy();
  expect(within(tla).getByText("w/one")).toBeTruthy();
  expect(within(tla).getByText("model").getAttribute("title")).toBe(`${TLA} · Demo`);
  expect(tla.textContent).not.toContain(TLA); // only the first 12 characters are drawn
  expect(within(tla).getByText("TLA · small")).toBeTruthy();
  // Compact 3-column layout: Job, CPU / States, controls.
  const heads = [...screen.getByRole("region", { name: "Running" }).querySelectorAll("th")].map((th) => th.textContent);
  expect(heads).toEqual(["Job", "CPU / States", ""]);
});

test("the_slot_badge_has_the_host_and_cpu_ids_and_the_memory_under_it", () => {
  render(front(FIXTURE));
  expect(within(row(TLA)).getByTitle("host · 0–3").textContent).toBe("host");
  expect(within(row(TLA)).getByText(/mem 8 GiB/)).toBeTruthy();
  expect(within(row("run-c")).getByTitle("host · 4–5").textContent).toBe("host");
});

test.each([
  [8, false, "host:general 8 CPUs"],
  [1, false, "host:general 1 CPU"],
  [8, true, "host:tla 8 CPUs"],
] as const)("a pool job with %i CPUs (lent=%s) shows %s", (cpus, pool_lent, label) => {
  const pooled = job({ id: "run-p", name: "pooled", cpus, pool_size: 16, pool_lent, mem_gib: 2 });
  render(front([pooled]));
  expect(within(row("run-p")).getByTitle(label).textContent).toBe("host");
  expect(within(row("run-p")).getByText(/mem 2 GiB/)).toBeTruthy();
});

// r[verify ui.model-progress]
test("running_shows_the_tla_job_time_cap_states_rate_and_eta_with_the_level", async () => {
  render(front(FIXTURE));
  const tla = row(TLA);
  expect(await within(tla).findByText("10m00s")).toBeTruthy();
  expect(within(tla).getByText("/ 1h00m")).toBeTruthy();
  expect(within(tla).getByTitle(/^since \d/)).toBeTruthy();
  expect(within(tla).getByText(/12\.4M/)).toBeTruthy();
  expect(within(tla).getByText(/distinct/)).toBeTruthy();
  expect(within(tla).getByText(/6\.2M\/min/)).toBeTruthy(); // per minute
  expect(within(tla).getByText(/20 queued · lvl 9/)).toBeTruthy();
  expect(within(tla).getByText("9m00s")).toBeTruthy(); // eta
});

test("a_container_only_running_table_shows_cpu_instead_of_model_columns", () => {
  render(front([RUNNING_CONTAINER, FROZEN, HELD, QUEUED]));
  const card = within(screen.getByRole("region", { name: "Running" }));
  expect(card.getAllByRole("columnheader").map((head) => head.textContent)).toEqual(["Job", "CPU", ""]);
  expect(card.getByText("1.7 of 2 CPUs")).toBeTruthy();
  expect(card.getByRole("button", { name: "Container job" })).toBeTruthy();
  const graph = card.getByRole("img", { name: /CPU use over time/ });
  expect(graph.querySelector("line[stroke-dasharray]")).toBeTruthy();
  expect(graph.querySelector("polyline")?.getAttribute("points")?.split(" ")).toHaveLength(3);
});

// r[verify ui.sample-freshness]
test("a running container without samples does not report zero CPU use", () => {
  render(front([job({ id: "new" })]));
  const container = within(row("new"));
  expect(container.getByText("no reading: not sampled yet")).toBeTruthy();
  expect(container.queryByRole("img", { name: /CPU use over time/ })).toBeNull();
});

// r[verify ui.sample-freshness]
test("a stale CPU reading shows its age instead of a zero", () => {
  render(front([
    job({ id: "stale", elapsed_s: 51, cpu_series: [{ t: 7, cpu: 0 }], cpu_reading_reason: "read timed out" }),
    job({ id: "idle", elapsed_s: 51, cpu_series: [{ t: 50, cpu: 0 }] }),
  ]));
  expect(within(row("stale")).getByText("no reading, last 44 s ago: read timed out")).toBeTruthy();
  expect(within(row("stale")).queryByRole("img", { name: /CPU use over time/ })).toBeNull();
  expect(within(row("idle")).getByText("0 of 2 CPUs")).toBeTruthy();
});

test("a missed pass does not hide a fresh reading", () => {
  render(front([job({ id: "missed", elapsed_s: 51, cpu_series: [{ t: 50, cpu: 1 }], cpu_reading_reason: "read timed out" })]));
  const cell = within(row("missed"));
  expect(cell.getByText("1 of 2 CPUs")).toBeTruthy();
  expect(cell.getByText("read timed out")).toBeTruthy();
});

test("a fresh partial reading shows CPU use and names the missing container", () => {
  const reason = "container workflow has no CPU rate: CPU counter unavailable";
  render(front([job({ id: "partial", elapsed_s: 51, cpu_series: [{ t: 50, cpu: 1 }], cpu_reading_reason: reason, cpu_reading_partial: true })]));
  const cell = within(row("partial"));
  expect(cell.getByText("1 of 2 CPUs")).toBeTruthy();
  expect(cell.getByText(reason)).toBeTruthy();
});

test("a_container_job_uses_the_model_columns_for_cpu_in_a_mixed_table", () => {
  render(front(FIXTURE));
  const container = row("run-c");
  expect(within(container).getByText("2m05s")).toBeTruthy();
  expect(within(container).queryByText("distinct")).toBeNull();
  expect(within(container).getByText("1.7 of 2 CPUs")).toBeTruthy();
  expect(within(row(TLA)).queryByRole("img", { name: /CPU use over time/ })).toBeNull();
  expect(api.job).not.toHaveBeenCalledWith("run-c");
});

test("controls_are_icon_buttons_and_cancel_asks_first", async () => {
  const control = vi.spyOn(api, "control").mockResolvedValue(undefined);
  render(front(FIXTURE));
  const names = (id: string) => within(within(row(id)).getByLabelText("controls")).getAllByRole("button").map((b) => b.getAttribute("aria-label"));
  expect(names(TLA)).toEqual(["Freeze", "Pause", "Cancel"]); // tlcq's order: cancel last
  expect(names("run-c")).toEqual(["Cancel"]); // a container job has no freeze or pause
  for (const id of [TLA, "run-c"]) expect(names(id).at(-1)).toBe("Cancel");
  expect(within(row("run-c")).getByRole("button", { name: "Cancel" }).textContent).toBe(""); // an icon
  fireEvent.click(within(row("run-c")).getByRole("button", { name: "Cancel" }));
  expect(control).not.toHaveBeenCalled();
  fireEvent.click(await screen.findByRole("button", { name: "Cancel the job" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("run-c", "cancel", undefined));
  expect(window.location.pathname).toBe("/"); // a control does not open the job
});

test("a_job_that_ends_leaves_running", () => {
  const view = render(front([RUNNING_CONTAINER, QUEUED]));
  expect(running()).toEqual(["run-c"]);
  view.rerender(front([{ ...RUNNING_CONTAINER, state: "ended", outcome: "passed" }, { ...QUEUED, state: "running" }]));
  expect(running()).toEqual(["queu"]);
});

/** The ids of the jobs a card lists, in its order. */
const listed = (name: string) => [...screen.getByRole("region", { name }).querySelectorAll("[data-job]")].map((r) => r.getAttribute("data-job"));
const cardRow = (name: string, id: string) => screen.getByRole("region", { name }).querySelector(`[data-job="${id}"]`) as HTMLElement;

// r[verify ui.queue-snapshot]
test("the_queue_card_lists_only_waiting_jobs_with_position_and_wait_reason", () => {
  render(front(FIXTURE));
  const queue = screen.getByRole("region", { name: "Queue" });
  expect(listed("Queue")).toEqual(["queu", "held"]); // by position; not running, frozen, paused or ended
  expect(within(queue).getByText("2")).toBeTruthy(); // the count pill
  const heads = [...queue.querySelectorAll("th")].map((th) => th.textContent);
  expect(heads).toEqual(["Job", "Expected"]);
  const waiting = cardRow("Queue", "queu");
  expect(within(waiting).getByText("later")).toBeTruthy(); // the same two-line job cell
  expect(within(waiting).getByText("wrq")).toBeTruthy();
  expect(within(waiting).getByText("waiting 3m05s")).toBeTruthy();
  expect(within(waiting).getByText("for memory")).toBeTruthy();
  const held = cardRow("Queue", "held");
  expect(within(held).getByText("held: wait for the fix", { selector: "summary" })).toBeTruthy();
  expect(within(held).getByText("parked").getAttribute("title")).toContain("Big");
  expect(within(held).getByRole("button", { name: "medium" })).toBeTruthy();
  expect(within(held).getByText("minutes to ~12 min").closest("td")).not.toBe(within(held).getByText("held: wait for the fix", { selector: "summary" }).closest("td"));
  expect(queue.textContent).not.toContain("Elapsed");
});

test("the_frozen_and_paused_cards_are_hidden_when_empty", () => {
  const view = render(front([RUNNING_CONTAINER, QUEUED, ENDED]));
  expect(screen.queryByRole("region", { name: "Frozen" })).toBeNull();
  expect(screen.queryByRole("region", { name: "Paused" })).toBeNull();
  view.rerender(front(FIXTURE));
  expect(listed("Frozen")).toEqual(["froz"]);
  expect(within(cardRow("Frozen", "froz")).getByText("frozen")).toBeTruthy();
  expect(listed("Paused")).toEqual(["paus"]);
  expect(within(screen.getByRole("region", { name: "Paused" })).getByText("1")).toBeTruthy();
  expect(within(cardRow("Paused", "paus")).getByText("paused")).toBeTruthy();
  expect(within(cardRow("Paused", "paus")).getByText("stopped")).toBeTruthy();
});

test("the_empty_queue_keeps_its_height_and_says_so", () => {
  render(front([RUNNING_CONTAINER, ENDED]));
  const queue = screen.getByRole("region", { name: "Queue" });
  const empty = within(queue).getByText("The queue is empty");
  expect(empty.className).toContain("py-10");
  expect(empty.className).toContain("text-center");
  expect(within(queue).getByText("0")).toBeTruthy();
  expect(listed("Queue")).toEqual([]);
});

test("priority_shows_only_when_not_the_default", () => {
  render(front([
    job({ id: "c-default", state: "queued", position: 1 }),
    job({ id: "c-urgent", state: "queued", position: 2, priority: 150 }),
    job({ id: "t-default", kind: "tla", state: "queued", position: 3 }),
    job({ id: "t-low", kind: "quint", state: "queued", position: 4, priority: 10 }),
  ]));
  const shown = (id: string) => within(cardRow("Queue", id)).queryByRole("button", { name: /^priority / })?.getAttribute("aria-label") ?? null;
  expect(shown("c-default")).toBeNull();
  expect(shown("c-urgent")).toBe("priority 150");
  expect(shown("t-default")).toBeNull();
  expect(shown("t-low")).toBe("priority 10");
});

test("the_cards_are_in_order_running_frozen_at_its_cap_paused_then_queue", () => {
  const capped = job({ id: "capd", kind: "tla", state: "paused", pause: { kind: "cap", text: "at its 300s cap; checkpoint s-2" } });
  render(front([...FIXTURE, capped]));
  expect(screen.getAllByRole("region").map((card) => card.getAttribute("aria-label"))).toEqual(["Running", "Frozen", "At its cap", "Paused", "Queue"]);
});

test("a_pool_combines_the_reasons_of_its_hosts_and_a_later_blank_does_not_erase_one", () => {
  const pool = [
    { host: "host", waiting: [{ id: "queu", waiting_for: "memory" }, { id: "held", waiting_for: "kind not supported" }] },
    { host: "mac", waiting: [{ id: "queu", waiting_for: null }, { id: "held", waiting_for: "pinned to host" }] },
  ] as unknown as Host[];
  render(
    <QueryClientProvider client={new QueryClient()}>
      <Front jobs={[QUEUED, job({ id: "third", state: "queued", position: 3 })]} hosts={pool} pending={false} onChanged={() => {}} />
    </QueryClientProvider>,
  );
  expect(within(cardRow("Queue", "queu")).getByText("for memory").title).toBe("memory on host"); // a later blank does not erase it
  expect(within(cardRow("Queue", "third")).queryByText(/on host|on mac/)).toBeNull(); // no reason at all
  cleanup();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <Front jobs={[job({ id: "both", state: "queued", position: 1 })]} hosts={[{ host: "host", waiting: [{ id: "both", waiting_for: "memory" }] }, { host: "mac", waiting: [{ id: "both", waiting_for: "pinned to host" }] }] as unknown as Host[]} pending={false} onChanged={() => {}} />
    </QueryClientProvider>,
  );
  expect(within(cardRow("Queue", "both")).getByText("for memory").title).toBe("memory on host; pinned to host on mac");
});

test("a_running_job_the_host_capped_says_so_in_words_under_its_memory", () => {
  const capped = job({ id: "cap-c", name: "cover", mem_gib: 8, memory_note: "declared 22 GiB, capped to 8 GiB" });
  render(front([capped, RUNNING_CONTAINER]));
  expect(within(row("cap-c")).getByText(/mem 8 GiB/)).toBeTruthy();
  expect(within(row("cap-c")).getByText(/declared 22 GiB, capped to 8 GiB/)).toBeTruthy();
  expect(within(row("run-c")).queryByText(/capped/)).toBeNull();
});
