// @vitest-environment jsdom
// A pause by the owner and a stop at the size's cap are different (#350): two cards, two counts, a count in the top bar for
// the cap stops only, and a resume that fits each.
import { afterEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Front } from "../src/pages/Front";
import { JobControls } from "../src/components/JobControls";
import { NeedsDecision, resumeSuggestion } from "../src/components/pause";
import { api, type Job, type Pause } from "../src/api/api";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const job = (over: Partial<Job>): Job => ({
  id: "j", name: "model", kind: "tla", state: "paused", outcome: "paused", priority: 50, source: { project: "wrq", worktree: "/w/one" }, host: "pve", size: "small",
  cpus: 4, cpu_ids: [], mem_gib: 8, queued_s_ago: 0, elapsed_s: 1800, position: null, lines: 0, live: true, note: null, hold: null, pause_requested: false, ...over,
});
const PROBE = { queue_percent: 45, growth_percent: 12, expanding: true };
const CAP: Pause = {
  kind: "cap",
  text: "at its 1800s cap; checkpoint snapshot-2",
  tla: { running_s: 1800, cap_s: 1800, probe: PROBE, estimate_note: null, progress: { depth: 9, generated: 3, distinct: 5, queue: 4, estimate: { state: "eta", eta_ms: 540_000, confidence: "firm" } } },
};
const REQUESTED = job({ id: "asked", name: "asked-model", pause: { kind: "requested", text: "paused on request; checkpoint recover" } });
const CAPPED = job({ id: "capd", name: "capped-model", pause: CAP });
const INTERRUPTED = job({ id: "intr", name: "cut-model", pause: { kind: "interrupted", text: "interrupted by a host restart" } });
const FAILED = job({ id: "fail", name: "failed-model", pause: { kind: "resume_failed", text: "after resume failed: cap reached but no complete checkpoint was retained" } });
const OLD = job({ id: "old", name: "old-model" }); // a coordinator from before kinds sends no pause

const CAP_GUIDANCE = [
  "Stopped at its 1800 s cap after 30m00s of running; the checkpoint is kept.",
  'Who: the job owner ("Alice"), from /w/one.',
  "wrq tla resume capd --size medium",
  "If nobody acts: the job stays paused and keeps its checkpoint; logs may expire.",
];
const FAILED_GUIDANCE = [
  "The resume failed: checker did not complete: exit 255; the checkpoint is kept. Cancel it, or rerun it at a smaller size.",
  CAP_GUIDANCE[1]!,
  "wrq cancel fail",
  CAP_GUIDANCE[3]!,
] as const;
const controls = (j: Job) => (
  <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
    <JobControls job={j} onChanged={() => {}} />
  </QueryClientProvider>
);
const withGuidance = (base: Job, steps: readonly string[]): Job => ({ ...base, next_steps: [...steps] });

const front = (jobs: Job[]) => (
  <QueryClientProvider client={new QueryClient()}>
    <Front jobs={jobs} hosts={[]} pending={false} onChanged={() => {}} />
  </QueryClientProvider>
);
const listed = (name: string) => [...screen.getByRole("region", { name }).querySelectorAll("[data-job]")].map((r) => r.getAttribute("data-job"));
const shownGuidance = (view: ReturnType<typeof within>) =>
  within(view.getByRole("list", { name: "What to do next" })).getAllByRole("listitem").map((line) => line.textContent);

test("the_page_lists_paused_jobs_and_cap_stops_in_two_cards_each_with_its_count", () => {
  render(front([REQUESTED, CAPPED, INTERRUPTED, FAILED, OLD]));
  // What waits for the owner is paused, whoever paused it; a job from before kinds reads as the owner's pause.
  expect(listed("Paused").sort()).toEqual(["asked", "fail", "intr", "old"]);
  expect(within(screen.getByRole("region", { name: "Paused" })).getByText("4")).toBeTruthy();
  expect(listed("At its cap")).toEqual(["capd"]);
  expect(within(screen.getByRole("region", { name: "At its cap" })).getByText("1")).toBeTruthy();
  expect(within(screen.getByRole("region", { name: "At its cap" })).getByText("needs a decision")).toBeTruthy();
});

test("each_kind_is_a_word_of_its_own_and_the_text_says_which_came_first", () => {
  render(front([REQUESTED, CAPPED, INTERRUPTED, FAILED]));
  const row = (card: string, id: string) => within(screen.getByRole("region", { name: card }).querySelector(`[data-job="${id}"]`) as HTMLElement);
  expect(row("Paused", "asked").getByText("paused")).toBeTruthy();
  expect(row("Paused", "asked").getByText("paused on request; checkpoint recover")).toBeTruthy();
  expect(row("Paused", "intr").getByText("interrupted")).toBeTruthy();
  expect(row("Paused", "fail").getByText("resume failed")).toBeTruthy();
  expect(row("Paused", "fail").queryByRole("button", { name: "Resume" })).toBeNull();
  expect(row("At its cap", "capd").getByText("at its cap")).toBeTruthy();
  expect(row("At its cap", "capd").getByText("at its 1800s cap; checkpoint snapshot-2")).toBeTruthy();
});

test("a_failed_resume_shows_the_failure_owner_cancellation_and_smaller_run_but_no_resume", () => {
  const failed = withGuidance({ ...FAILED, size: "medium" }, FAILED_GUIDANCE);
  render(front([failed]));
  const card = within(screen.getByRole("region", { name: "Paused" }));
  expect(card.queryByRole("button", { name: "Resume" })).toBeNull();
  expect(shownGuidance(card)).toEqual(FAILED_GUIDANCE);
  expect(card.getByRole("button", { name: "Cancel" })).toBeTruthy();
  cleanup();
  render(controls(failed));
  expect(screen.queryByRole("button", { name: "Resume" })).toBeNull();
  expect(shownGuidance(screen)).toEqual(FAILED_GUIDANCE);
});

test.each([
  ["At its cap", CAPPED, CAP_GUIDANCE],
  ["Paused", INTERRUPTED, ["Interrupted by a host restart; the checkpoint is kept.", CAP_GUIDANCE[1]!, "wrq tla resume intr", CAP_GUIDANCE[3]!]],
] as const)("the %s card shows the four guidance lines and keeps the Resume form", (title, stopped, lines) => {
  render(front([withGuidance(stopped, lines)]));
  const card = within(screen.getByRole("region", { name: title }));
  expect(shownGuidance(card)).toEqual(lines);
  expect(card.getByLabelText("Timeout (minutes)")).toBeTruthy();
  expect(card.getByRole("button", { name: "Resume" })).toBeTruthy();
});

test("the displayed resume command stays in sync with the form inputs", async () => {
  vi.spyOn(api, "config").mockResolvedValue({
    hosts: [
      {
        host: "pve",
        config: {
          sizes: {
            small: { cpus: 4, memory_mib: 15360, time_cap_secs: 300 },
            medium: { cpus: 8, memory_mib: 30720, time_cap_secs: 1800 },
            big: { cpus: 12, memory_mib: 71680, time_cap_secs: 10800 },
          },
        },
      },
    ],
  } as never);
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <JobControls job={withGuidance(CAPPED, CAP_GUIDANCE)} onChanged={() => {}} />
    </QueryClientProvider>,
  );
  await waitFor(() => expect(screen.getByRole("option", { name: "medium (8 CPUs, 30 GiB, 30m00s)" })).toBeTruthy());
  expect(screen.getByRole("option", { name: "big (12 CPUs, 70 GiB, 3h00m)" })).toBeTruthy();
  expect(shownGuidance(screen)[2]).toBe("wrq tla resume capd --size medium");
  fireEvent.change(screen.getByLabelText("Size"), { target: { value: "big" } });
  expect(shownGuidance(screen)[2]).toBe("wrq tla resume capd --size big");
  fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "120" } });
  fireEvent.change(screen.getByLabelText("Memory (GiB)"), { target: { value: "64" } });
  expect(shownGuidance(screen)[2]).toBe("wrq tla resume capd --size big --timeout 120m --memory 64g");
  fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "1.5" } });
  fireEvent.change(screen.getByLabelText("Memory (GiB)"), { target: { value: "1.5" } });
  expect(shownGuidance(screen)[2]).toBe("wrq tla resume capd --size big --timeout 90s --memory 1536m");
  fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "0" } });
  fireEvent.change(screen.getByLabelText("Memory (GiB)"), { target: { value: "-5" } });
  expect(shownGuidance(screen)[2]).toBe("wrq tla resume capd --size big");
});

test("a_cap_stop_shows_the_cap_the_time_it_ran_the_size_the_probe_and_the_estimate", () => {
  render(front([CAPPED]));
  const row = within(screen.getByRole("region", { name: "At its cap" }));
  expect(row.getByText("cap 30m00s · ran 30m00s · size small")).toBeTruthy();
  expect(row.getByText("more time likely needed")).toBeTruthy();
  expect(row.getByText(/queue 45% of distinct states, growth 12% of distinct states/)).toBeTruthy();
  expect(row.getByText("eta 9m00s")).toBeTruthy();
});

test("a_custom_cap_stop_uses_the_enforced_cap_for_the_note_and_resume", () => {
  const custom = job({ size: "big", checkpoint_workers: 4, cap_s: 300, enforced_cap_s: 3600, pause: { ...CAP, tla: { ...CAP.tla!, cap_s: 3600, running_s: 3600 } } });
  render(front([custom]));
  expect(within(screen.getByRole("region", { name: "At its cap" })).getByText("cap 1h00m · ran 1h00m · size big")).toBeTruthy();
  expect(resumeSuggestion(custom)).toEqual({ timeout: 120 });
  cleanup();
  render(controls(custom));
  expect((screen.getByLabelText("Timeout (minutes)") as HTMLInputElement).value).toBe("120");
});

test("the_top_bar_counts_only_the_cap_stops_as_needing_a_decision", () => {
  const view = render(<NeedsDecision jobs={[REQUESTED, INTERRUPTED, FAILED, OLD]} />);
  expect(view.container.textContent).toBe(""); // a pause waits for the owner, not for a decision
  view.rerender(<NeedsDecision jobs={[REQUESTED, CAPPED]} />);
  expect(screen.getByText("1 needs a decision")).toBeTruthy();
  view.rerender(<NeedsDecision jobs={[CAPPED, job({ id: "c2", pause: CAP })]} />);
  expect(screen.getByText("2 need a decision")).toBeTruthy();
});

test("a_cap_stops_resume_is_filled_in_with_the_next_size_and_a_pause_resumes_as_it_is", async () => {
  const control = vi.spyOn(api, "control").mockResolvedValue(undefined);
  render(controls(CAPPED));
  expect((screen.getByLabelText("Size") as HTMLSelectElement).value).toBe("medium");
  expect((screen.getByLabelText("Timeout (minutes)") as HTMLInputElement).value).toBe("");
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("capd", "resume", { size: "medium" }));
  cleanup();
  control.mockClear();
  render(controls(REQUESTED));
  expect((screen.getByLabelText("Size") as HTMLSelectElement).value).toBe("");
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("asked", "resume", {}));
});

test("a_tlc_cap_stop_or_the_biggest_size_is_suggested_a_longer_cap_not_a_size", () => {
  const tlc = { ...CAPPED, checkpoint_workers: 4 };
  expect(resumeSuggestion(tlc)).toEqual({ timeout: 60 }); // twice the 30 minute cap; TLC recovers only with its own workers
  expect(resumeSuggestion({ ...CAPPED, size: "big" })).toEqual({ timeout: 60 });
  expect(resumeSuggestion({ ...CAPPED, size: "medium" })).toEqual({ size: "big" });
  expect(resumeSuggestion({ ...CAPPED, pause: { kind: "cap", text: "t" } })).toEqual({ size: "medium" });
  expect(resumeSuggestion({ size: "big", checkpoint_workers: null, pause: { kind: "cap", text: "t" } })).toEqual({});
  render(controls(tlc));
  expect(screen.queryByLabelText("Size")).toBeNull();
  expect((screen.getByLabelText("Timeout (minutes)") as HTMLInputElement).value).toBe("60");
  expect(screen.getByText(/lets it go on/).textContent).toContain("a longer cap lets it go on");
});

test("a_job_page_open_as_the_job_reaches_its_cap_gets_the_form_filled_in", () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrap = (j: Job) => (
    <QueryClientProvider client={client}>
      <JobControls job={j} onChanged={() => {}} />
    </QueryClientProvider>
  );
  const view = render(wrap({ ...CAPPED, state: "running", pause: null }));
  view.rerender(wrap(CAPPED));
  expect((screen.getByLabelText("Size") as HTMLSelectElement).value).toBe("medium");
});
