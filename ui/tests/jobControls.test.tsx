// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { JobControls, promptPlace } from "../src/components/JobControls";
import { api, type JobDetail } from "../src/api/api";

const job = (over: Partial<JobDetail> = {}) =>
  ({ id: "j1", name: "model", kind: "tla", state: "running", outcome: null, priority: 5, hold: null, pause_requested: false, size: "small", ...over }) as JobDetail;

let control: ReturnType<typeof vi.spyOn>;
let priority: ReturnType<typeof vi.spyOn>;
const refreshed = vi.fn();

beforeEach(() => {
  control = vi.spyOn(api, "control").mockResolvedValue(undefined);
  priority = vi.spyOn(api, "priority").mockResolvedValue(undefined);
  refreshed.mockClear();
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const wrap = (ui: React.ReactElement) => (
  <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
    {ui}
  </QueryClientProvider>
);
const show = (j: JobDetail) => render(wrap(<JobControls job={j} onChanged={refreshed} />));
/** The names of the buttons the controls offer, in the page's order. */
const offered = () => screen.queryAllByRole("button").map((b) => b.textContent);

// r[verify ui.job-controls]
test("container_jobs_offer_only_cancel_and_reprioritise", () => {
  show(job({ kind: "container", state: "queued" }));
  expect(offered()).toEqual(["Set priority", "Cancel"]);
  cleanup();
  show(job({ kind: "container", state: "running" }));
  expect(offered()).toEqual(["Set priority", "Cancel"]);
  // Only a queued job takes a new priority, so the form is there and off.
  expect((screen.getByRole("button", { name: "Set priority" }) as HTMLButtonElement).disabled).toBe(true);
  expect((screen.getByLabelText("Priority") as HTMLInputElement).disabled).toBe(true);
});

// r[verify ui.job-controls]
test("tla_jobs_offer_all_controls", () => {
  show(job({ state: "running" }));
  expect(offered()).toEqual(["Set priority", "Freeze", "Pause", "Cancel"]);
  cleanup();
  show(job({ state: "frozen" }));
  expect(offered()).toEqual(["Set priority", "Unfreeze", "Cancel"]);
  cleanup();
  show(job({ state: "queued" }));
  expect(offered()).toEqual(["Set priority", "Hold", "Cancel"]);
  expect((screen.getByRole("button", { name: "Set priority" }) as HTMLButtonElement).disabled).toBe(false);
  cleanup();
  show(job({ state: "held", hold: "waiting for the fix" }));
  expect(offered()).toEqual(["Set priority", "Release", "Cancel"]);
  expect(screen.getByText(/waiting for the fix/)).toBeTruthy();
  cleanup();
  show(job({ state: "paused", outcome: "paused" }));
  expect(offered()).toEqual(["Resume", "Cancel"]); // cancelling a paused job discards its checkpoint
  expect(screen.getByLabelText("Size")).toBeTruthy();
  expect(screen.getByLabelText("Timeout (minutes)")).toBeTruthy();
  expect(screen.getByLabelText("Memory (GiB)")).toBeTruthy();
  cleanup();
  show(job({ state: "ended", outcome: "passed" }));
  expect(offered()).toEqual([]);
});

// r[verify ui.job-controls]
test("a_quint_job_offers_the_same_controls_as_a_tla_job", () => {
  show(job({ kind: "quint", state: "running" }));
  expect(offered()).toEqual(["Set priority", "Freeze", "Pause", "Cancel"]);
});

test("a_requested_pause_cannot_be_asked_again", () => {
  show(job({ pause_requested: true }));
  const pause = screen.getByRole("button", { name: "Pause requested" }) as HTMLButtonElement;
  expect(pause.disabled).toBe(true);
});

// r[verify ui.confirm-control]
test("destructive_controls_ask_for_confirmation", async () => {
  for (const [verb, label, confirm] of [
    ["cancel", "Cancel", "Cancel the job"],
    ["pause", "Pause", "Pause at the next checkpoint"],
    ["freeze", "Freeze", "Freeze the job"],
  ] as const) {
    control.mockClear();
    show(job());
    fireEvent.click(screen.getByRole("button", { name: label }));
    // Nothing is sent until the prompt is confirmed, and the prompt says what it will do.
    expect(control).not.toHaveBeenCalled();
    const prompt = screen.getByRole("alertdialog");
    expect(prompt.textContent).toContain("j1");
    // Keeping the job as it is closes the prompt and sends nothing.
    fireEvent.click(screen.getByRole("button", { name: "Keep it as it is" }));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(control).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: label }));
    fireEvent.click(screen.getByRole("button", { name: confirm }));
    await waitFor(() => expect(control).toHaveBeenCalledWith("j1", verb, undefined));
    await waitFor(() => expect(refreshed).toHaveBeenCalled());
    expect(screen.queryByRole("alertdialog")).toBeNull();
    refreshed.mockClear();
    cleanup();
  }
});

test("a_row_prompt_leaves_the_card_so_its_overflow_cannot_clip_it", () => {
  const id = "a0c870853b39de0a8966520eec8ad71f14ee09ecd3aa";
  const view = render(wrap(<JobControls compact job={job({ id })} onChanged={refreshed} />));
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  const prompt = screen.getByRole("alertdialog");
  // It hangs from the body, not from the controls, with the whole id in its text and room to wrap it.
  expect(view.container.contains(prompt)).toBe(false);
  expect(prompt.parentElement).toBe(document.body);
  expect(prompt.textContent).toContain(id);
  expect(prompt.className).toContain("[overflow-wrap:anywhere]");
  fireEvent.click(screen.getByRole("button", { name: "Keep it as it is" }));
  expect(screen.queryByRole("alertdialog")).toBeNull();
});

test("a_row_prompt_lies_inside_the_viewport_at_every_width", () => {
  // The buttons' right edge as a 1440 and a 900 px page puts it, then at the page's right edge, then on a phone.
  for (const [view, right, left, width] of [[1440, 1330, 1042, 288], [900, 860, 572, 288], [900, 899, 596, 288], [400, 380, 92, 288], [400, 100, 16, 288], [300, 290, 16, 268]] as const) {
    const at = promptPlace({ right, bottom: 200 }, view, 0, 0);
    expect(at).toEqual({ top: 204, left, width });
    expect(at.left).toBeGreaterThanOrEqual(16);
    expect(at.left + at.width).toBeLessThanOrEqual(view - 16);
  }
  // Page coordinates: the scroll offsets are added.
  expect(promptPlace({ right: 860, bottom: 200 }, 900, 5, 300)).toEqual({ top: 504, left: 577, width: 288 });
});

test("a_row_prompt_follows_its_buttons_when_the_layout_moves", async () => {
  const rect = { right: 860, bottom: 200 };
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(() => rect as DOMRect);
  vi.spyOn(document.documentElement, "clientWidth", "get").mockReturnValue(900);
  render(wrap(<JobControls compact job={job()} onChanged={refreshed} />));
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  const prompt = screen.getByRole("alertdialog");
  expect(prompt.style.left).toBe("572px");
  expect(prompt.style.width).toBe("288px");
  // A row above leaves, and the table scrolls sideways: the box moves with the buttons, with no resize.
  rect.bottom = 150;
  rect.right = 700;
  await waitFor(() => expect(prompt.style.top).toBe("154px"));
  expect(prompt.style.left).toBe("412px");
});

test("the_other_controls_act_at_once", async () => {
  show(job({ state: "frozen" }));
  fireEvent.click(screen.getByRole("button", { name: "Unfreeze" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "unfreeze", undefined));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  cleanup();

  show(job({ state: "held", hold: "" }));
  fireEvent.click(screen.getByRole("button", { name: "Release" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "release", undefined));
  cleanup();

  show(job({ state: "queued" }));
  fireEvent.change(screen.getByLabelText("Reason"), { target: { value: "wait for the cache" } });
  fireEvent.click(screen.getByRole("button", { name: "Hold" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "hold", { reason: "wait for the cache" }));
});

test("a_queued_job_takes_a_new_priority", async () => {
  show(job({ state: "queued", priority: 5 }));
  expect((screen.getByLabelText("Priority") as HTMLInputElement).value).toBe("5");
  fireEvent.change(screen.getByLabelText("Priority"), { target: { value: "-3" } });
  fireEvent.click(screen.getByRole("button", { name: "Set priority" }));
  await waitFor(() => expect(priority).toHaveBeenCalledWith("j1", -3));
  await waitFor(() => expect(refreshed).toHaveBeenCalled());
});

// r[verify ui.resume-form]
test("the_resume_form_sends_size_timeout_and_memory", async () => {
  show(job({ state: "paused", outcome: "paused" }));
  fireEvent.change(screen.getByLabelText("Size"), { target: { value: "big" } });
  fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "90" } });
  fireEvent.change(screen.getByLabelText("Memory (GiB)"), { target: { value: "48" } });
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "resume", { size: "big", timeout_secs: 5400, memory_mib: 49152 }));
  await waitFor(() => expect(refreshed).toHaveBeenCalled());
});

// r[verify ui.resume-form]
test("the_resume_form_sends_only_what_was_filled_in", async () => {
  show(job({ state: "paused", outcome: "paused" }));
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "resume", {}));
  cleanup();

  control.mockClear();
  show(job({ state: "paused", outcome: "paused" }));
  fireEvent.change(screen.getByLabelText("Memory (GiB)"), { target: { value: "1.5" } });
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "resume", { memory_mib: 1536 }));
});

test("cancelling_a_paused_job_asks_first", async () => {
  show(job({ state: "paused", outcome: "paused" }));
  fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
  expect(control).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Cancel the job" }));
  await waitFor(() => expect(control).toHaveBeenCalledWith("j1", "cancel", undefined));
});

test("a_timeout_under_a_second_is_refused", () => {
  show(job({ state: "paused", outcome: "paused" }));
  fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "0.001" } });
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  expect(control).not.toHaveBeenCalled();
  expect(screen.getByRole("alert").textContent).toContain("at least one second");
});

test("the_priority_field_follows_a_change_made_elsewhere", () => {
  const view = show(job({ state: "queued", priority: 5 }));
  view.rerender(wrap(<JobControls job={job({ state: "queued", priority: 9 })} onChanged={refreshed} />));
  expect((screen.getByLabelText("Priority") as HTMLInputElement).value).toBe("9");
});

// r[verify ui.resume-form]
test("the_resume_form_refuses_a_bad_number_without_sending", () => {
  show(job({ state: "paused", outcome: "paused" }));
  fireEvent.change(screen.getByLabelText("Timeout (minutes)"), { target: { value: "-5" } });
  fireEvent.click(screen.getByRole("button", { name: "Resume" }));
  expect(control).not.toHaveBeenCalled();
  expect(screen.getByRole("alert").textContent).toContain("Timeout");
});

// r[verify ui.control-errors]
test("a_refused_control_shows_the_server_error", async () => {
  control.mockRejectedValue(new Error("only a running job can freeze"));
  show(job({ state: "frozen" }));
  fireEvent.click(screen.getByRole("button", { name: "Unfreeze" }));
  expect((await screen.findByRole("alert")).textContent).toContain("only a running job can freeze");
  expect(refreshed).toHaveBeenCalled(); // the page re-reads the job, which may have moved on
});

test("the_api_posts_each_verb_and_patches_the_priority", async () => {
  vi.restoreAllMocks();
  const fetched = vi.fn(async () => new Response("{}", { status: 200 }));
  vi.stubGlobal("fetch", fetched);
  await api.control("j1", "freeze");
  await api.control("j1", "hold", { reason: "why" });
  await api.priority("j1", 7);
  expect(fetched.mock.calls).toEqual([
    ["/api/v1/jobs/j1/freeze", { method: "POST" }],
    ["/api/v1/jobs/j1/hold", { method: "POST", headers: { "content-type": "application/json" }, body: '{"reason":"why"}' }],
    ["/api/v1/jobs/j1/priority", { method: "PATCH", headers: { "content-type": "application/json" }, body: '{"priority":7}' }],
  ]);
  vi.stubGlobal("fetch", async () => new Response('{"error":"only a queued job can change priority"}', { status: 409 }));
  await expect(api.priority("j1", 1)).rejects.toThrow("only a queued job can change priority");
  vi.stubGlobal("fetch", async () => new Response("<html>", { status: 502 }));
  await expect(api.control("j1", "cancel")).rejects.toThrow("/api/v1/jobs/j1/cancel: 502");
  vi.unstubAllGlobals();
});
