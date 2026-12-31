// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "../src/App";
import { Hosts } from "../src/pages/Hosts";
import { Queue } from "../src/components/Queue";
import { api, type Disk, type Host, type Job } from "../src/api/api";

const job = (over: Partial<Job>): Job => ({
  id: "j", name: "check", kind: "container", state: "running", outcome: null, priority: 100, source: { project: "wrq", worktree: "/w/one" }, host: "host",
  cpus: 2, cpu_ids: [], mem_gib: 1, queued_s_ago: 0, elapsed_s: 0, position: null, lines: 0, live: true, note: null, hold: null, pause_requested: false, ...over,
});
const JOBS = [
  job({ id: "run1", name: "tests" }),
  job({ id: "run2", name: "lint" }),
  job({ id: "wait1", name: "later", state: "queued", position: 1 }),
  job({ id: "wait2", name: "last", state: "queued", position: 2 }),
  job({ id: "wait3", name: "parked", kind: "tla", state: "held", position: 3, hold: "the fix" }),
  job({ id: "gone", name: "old", state: "ended", outcome: "passed", live: false }),
];
const SINCE = new Date(2026, 10, 19, 14, 2).getTime();
const HOLD = { since: new Date(SINCE).toISOString(), reason: "deploying 3f2a9c1" };

let hold: ReturnType<typeof vi.spyOn>;
let release: ReturnType<typeof vi.spyOn>;
let status: ReturnType<typeof vi.spyOn>;
let queue: ReturnType<typeof vi.spyOn>;
const DRAIN = {
  jobs: [
    { id: "run1", name: "cargo test", host: "host", running_s: 300, cap_s: 2700, left_s: 2400 },
    { id: "run2", name: "lint", host: "host", running_s: 3300, cap_s: 3600, left_s: 300 },
  ],
  idle_in_s: 2400,
};

beforeEach(() => {
  window.history.replaceState(null, "", "/");
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: JOBS });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  status = vi.spyOn(api, "status").mockResolvedValue({ recovering: null, queue_hold: null });
  hold = vi.spyOn(api, "holdQueue").mockResolvedValue(undefined);
  release = vi.spyOn(api, "releaseQueue").mockResolvedValue(undefined);
  queue = vi.spyOn(api, "queue").mockResolvedValue({ queue_hold: HOLD, drain: DRAIN });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const app = () => (
  <QueryClientProvider client={new QueryClient()}>
    <App />
  </QueryClientProvider>
);
const bar = () => document.querySelector("header") as HTMLElement;

test("the bar hides healthy disk and memory, and alerts only when disk is low or short", async () => {
  const gib = 2 ** 30;
  const disk = (free: number, floor: number, short = false) => ({ filesystem: "/data", free_bytes: free * gib, total_bytes: 590 * gib, floor_bytes: floor * gib, short });
  const h = (name: string, disks: Disk[]) => ({ host: name, cpus: [], free_memory_mib: 1024, waiting: [], disk: disks }) as Host;
  const spy = vi.mocked(api.hosts);

  // Healthy disk + memory are shown on the Hosts page, not in the top bar.
  spy.mockResolvedValue([h("host", [disk(100, 59, false)]), h("other", [disk(200, 59)]), h("empty", [])]);
  window.history.replaceState(null, "", "/hosts");
  const healthy = render(app());
  await screen.findByRole("heading", { name: "Hosts and ledger" });
  fireEvent.click(screen.getByText("Connection details"));
  expect(screen.getByText("3/3 hosts up")).toBeTruthy();
  await waitFor(() => expect(screen.getByText("Last refresh").nextElementSibling?.textContent).toMatch(/\d:\d{2}:\d{2}/));
  expect(within(bar()).queryByLabelText(/Live|Connecting|hosts up/i)).toBeNull();
  expect(within(bar()).queryByText(/disk/i)).toBeNull();
  expect(within(bar()).queryByText(/memory/i)).toBeNull();
  expect(within(bar()).queryByText(/snapshot|stale/i)).toBeNull();
  healthy.unmount();
  window.history.replaceState(null, "", "/");

  for (const [free, short, label, colour] of [
    [80, false, "host disk low", "text-amber-"],
    [12, true, "host disk short", "text-red-"],
  ] as const) {
    spy.mockResolvedValue([h("host", [disk(free, 59, short)]), h("other", [disk(200, 59)]), h("empty", [])]);
    const view = render(app());
    const alert = await within(bar()).findByText(label);
    expect(alert.className).toContain(colour);
    expect(alert.title).toContain("new jobs are not admitted while free space is under the floor");
    expect(alert.title).toContain("host · /data");
    expect(alert.title).toContain("other · /data");
    view.unmount();
  }
});

test("the worst disk alert is relative to its floor across filesystems and hosts", async () => {
  const gib = 2 ** 30;
  const disk = (filesystem: string, free: number, floor: number) => ({ filesystem, free_bytes: free * gib, total_bytes: 590 * gib, floor_bytes: floor * gib, short: false });
  vi.mocked(api.hosts).mockResolvedValue([
    { host: "host", free_memory_mib: 0, waiting: [], disk: [disk("/small", 10, 1), disk("/large", 100, 80)] } as Host,
    { host: "other", free_memory_mib: 0, waiting: [], disk: [disk("/other", 20, 10)] } as Host,
  ]);
  render(app());
  const alert = await within(bar()).findByText("host disk low");
  expect(alert.className).toContain("text-amber-");
  expect(alert.title).toContain("host · /small");
  expect(alert.title).toContain("host · /large");
  expect(alert.title).toContain("other · /other");
});

test("queue disk reason repeats its host's figures", () => {
  const gib = 2 ** 30;
  const hosts = [{ host: "host", disk: [{ filesystem: "/data", free_bytes: 12 * gib, total_bytes: 590 * gib, floor_bytes: 59 * gib, short: true }], waiting: [{ id: "wait1", waiting_for: "disk space" }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  expect(screen.getByText("Disk: 12 GiB free").title).toContain("12.0 GiB free of 590 GiB · floor 59 GiB");
});

test("a newer job list invalidates an older CPU reservation on the Queue", () => {
  const holder = "40b617a2559345a8ad4cee63b2514700";
  const reason = `held for ${holder} (waiting 30m8s); tests pool: actual room 5.6 of 16`;
  const order = (seq: number) => ({ epoch: "runner-a", seq });
  const hosts: Host[] = [{
    host: "host", tla_cpus: [], general_cpus: [], cpus: [], free_memory_mib: 1024,
    snapshot: order(2),
    waiting: [{ id: "wait1", waiting_for: reason, why: reason, short: reason }],
  }];
  const page = (state: Job["state"], snapshot?: Job["snapshot"]) => {
    const jobs = [...JOBS, job({ id: holder, state, snapshot })];
    return <Queue jobs={jobs} hosts={hosts} pending={false} />;
  };
  const heldFor = /held for .*waiting 30m8s/i;
  const view = render(page("queued", order(2)));
  expect(screen.getAllByText(heldFor).length).toBeGreaterThanOrEqual(1);
  for (const state of ["running", "ended", "held"] as const) {
    view.rerender(page(state, order(3)));
    expect(screen.queryByText(heldFor)).toBeNull();
    expect(screen.queryByTitle(heldFor)).toBeNull();
  }
  // An older snapshot may still show an attempt running before it was requeued.
  for (const snapshot of [order(1), order(2), { epoch: "runner-b", seq: 3 }, undefined]) {
    view.rerender(page("running", snapshot));
    expect(screen.getAllByText(heldFor).length).toBeGreaterThanOrEqual(1);
  }
});

test("a_free_queue_has_a_hold_button_in_the_bar_and_no_banner", async () => {
  render(app());
  const button = within(bar()).getByRole("button", { name: "Hold the queue" });
  expect(button.getAttribute("title")).toBe("Hold the queue");
  expect(button.textContent).toBe(""); // an icon button
  expect(button.querySelector("svg")).toBeTruthy();
  // Next to the host config button, which stays the last of the bar.
  expect(button.parentElement?.nextElementSibling).toBe(within(bar()).getByRole("link", { name: "Host config" }));
  await waitFor(() => expect(status).toHaveBeenCalled());
  expect(screen.queryByRole("status")).toBeNull();
});

test("the_hold_asks_first_says_what_it_does_and_takes_an_optional_reason", async () => {
  render(app());
  fireEvent.click(within(bar()).getByRole("button", { name: "Hold the queue" }));
  const dialog = await screen.findByRole("alertdialog", { name: "Confirm hold" });
  expect(dialog.textContent).toContain("No new job starts. Running jobs continue.");
  expect(hold).not.toHaveBeenCalled();
  // Keeping the queue running closes the question and calls nothing.
  fireEvent.click(within(dialog).getByRole("button", { name: "Keep the queue running" }));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  expect(hold).not.toHaveBeenCalled();
  // Confirming holds it, with the reason typed.
  fireEvent.click(within(bar()).getByRole("button", { name: "Hold the queue" }));
  const again = await screen.findByRole("alertdialog");
  fireEvent.change(within(again).getByLabelText("Reason"), { target: { value: "deploying 3f2a9c1" } });
  fireEvent.click(within(again).getByRole("button", { name: "Hold the queue" }));
  await waitFor(() => expect(hold).toHaveBeenCalledWith("deploying 3f2a9c1"));
  await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
});

test("a_refused_hold_shows_the_servers_words", async () => {
  hold.mockRejectedValue(new Error("the coordinator is stopping"));
  render(app());
  fireEvent.click(within(bar()).getByRole("button", { name: "Hold the queue" }));
  fireEvent.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Hold the queue" }));
  expect((await screen.findByRole("alert")).textContent).toContain("the coordinator is stopping");
});

test("a_held_queue_shows_the_banner_on_every_page_and_one_click_releases_it", async () => {
  status.mockResolvedValue({ recovering: null, queue_hold: HOLD });
  for (const path of ["/", "/hosts", "/ended"]) {
    window.history.replaceState(null, "", path);
    const view = render(app());
    const banner = await screen.findByRole("status");
    // 2 running; 3 waiting (two queued and one held by itself); the ended job is none of them.
    expect(banner.textContent).toContain("Queue held since");
    expect(banner.textContent).toContain(new Date(SINCE).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }));
    expect(banner.textContent).toContain("2 running, 3 waiting across all hosts");
    expect(banner.textContent).toContain("deploying 3f2a9c1");
    expect(within(banner).getByRole("button", { name: "Release" })).toBeTruthy();
    view.unmount();
  }
  render(app());
  // The bar's button now releases, with no confirmation.
  const button = await within(bar()).findByRole("button", { name: "Release the queue" });
  expect(button.getAttribute("title")).toBe("Release the queue");
  fireEvent.click(button);
  await waitFor(() => expect(release).toHaveBeenCalledTimes(1));
  expect(screen.queryByRole("alertdialog")).toBeNull();
  fireEvent.click(within(await screen.findByRole("status")).getByRole("button", { name: "Release" }));
  await waitFor(() => expect(release).toHaveBeenCalledTimes(2));
  expect(hold).not.toHaveBeenCalled();
});

test("a_hold_without_a_reason_has_a_banner_without_one", async () => {
  status.mockResolvedValue({ recovering: null, queue_hold: { since: new Date(SINCE).toISOString(), reason: "" } });
  render(app());
  const banner = await screen.findByRole("status");
  expect(banner.textContent).toMatch(/waiting across all hosts\s*Release/); // no " · reason" between them
});

test.each([
  ["needs 8; tests pool: actual room 0.0 of 16 (12 of 16 CPUs declared; admission brake holding at 99.0% load); lent pool: actual room 3.0 of 12 (4 of 12 CPUs declared)", "Lent pool: 3 CPUs free"],
  ["#1 of 3, behind 0 jobs of higher priority; tests pool: 12 CPUs declared, 0 overbooked; tests pool: actual room 0.0 of 16 (12 of 16 CPUs declared; admission brake holding at 99.0% load)", "Tests brake: 99% load"],
  ["tests pool: actual room 4.0 of 16 (16 of 16 CPUs declared; ramping: clippy (4 CPUs, 12 s of 30 s left))", "Tests ramp: 12s left"],
  ["queue held since 20:51:44 (deploy)", "queue held since 20:51:44"],
])("the Expected cell shortens %s but keeps the full reason", (why, label) => {
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "CPUs", short: why.startsWith("needs 8;") ? "needs 8" : why, why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  const reason = screen.getByText(label);
  expect(reason.getAttribute("title")).toBe(why);
  expect(reason.closest("td")?.children).toHaveLength(2);
});

test.each([
  ["memory", "6.2 GiB free, need 8"],
  ["held for big: needs 70 GiB, 52 free", "Memory hold: 52 GiB free"],
])("the Queue shows %s rather than pool accounting", (waiting_for, label) => {
  const short = "needs 8.0 GiB; 6.2 GiB free of 120.0 GiB; — no cap";
  const why = "#1 of 3, behind 0 jobs of higher priority; tests pool: 20 CPUs declared, 4 overbooked; needs 8.0 GiB; 6.2 GiB free of 120.0 GiB; memory held by 4 jobs; — no cap";
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for, short, why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  expect(screen.getByText(label).title).toContain(why);
  if (waiting_for.startsWith("held")) expect(screen.getByText(label).title).toContain(waiting_for);
});

test.each([
  ["memory (8 GiB needed, 6.2 GiB free)", "6.2 GiB free, need 8"],
  ["memory (8 GiB counted plus 2 GiB overrun margin, 6.2 GiB free)", "6.2 GiB free, need 8+2"],
])("a lent-pool job shows %s ahead of pool state", (blocker, label) => {
  const pools = "tests pool 99.0%, lent pool 60.0%, 12 free lent CPUs";
  const waiting_for = `${blocker}; ${pools}`;
  const why = `#1 of 3, behind 0 jobs of higher priority; tests pool: 20 CPUs declared, 4 overbooked; ${pools}; ${blocker}`;
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for, short: why, why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  expect(screen.getByText(label).title).toContain(why);
});

test("the full reason opens from Expected without opening the job", () => {
  const why = "needs 8 CPUs; 0 free of 16 general; expected start in about 6m20s";
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "CPUs", short: why, why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  const reason = screen.getByText("0 CPUs free, need 8");
  const details = reason.closest("details");
  expect(details?.open).toBe(false);
  reason.focus();
  expect(document.activeElement).toBe(reason);
  fireEvent.click(reason);
  expect(details?.open).toBe(true);
  expect(within(details!).getByText(why)).toBeTruthy();
  expect(window.location.pathname).toBe("/");
});

test("queue_shows_server_numbers_and_full_sentence_in_the_title", () => {
  const short = "needs 8 CPUs; 0 free of 16 general; expected start in about 6m20s";
  const why = `#1 of 1; ${short}; assumes interchangeable CPUs; ignores lending, shares and holds`;
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "general CPUs", short, why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  const sentence = screen.getByText("0 CPUs free, need 8");
  expect(sentence.getAttribute("title")).toBe(why);
  expect(sentence.className).not.toContain("truncate");
  expect(screen.getAllByText(/waiting \d/).length).toBeGreaterThan(0);
});

test("long_waiting_sentence_stays_on_one_line_with_the_full_title", () => {
  const short = `needs 8 CPUs; ${"very long detail ".repeat(40)}`;
  const why = `${short}; complete estimate details`;
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "CPUs", short, why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  const sentence = screen.getByText("needs 8 CPUs");
  expect(sentence.className).not.toContain("truncate");
  expect(sentence.getAttribute("title")).toBe(why);
});

test("expanded queue wait keeps both pools' full room accounting", () => {
  const tests = `tests pool: actual room 3.0 of 16 [target 13.6 CPUs - busy 2.6 CPUs - ramp 8.0 CPUs - staged borrowers 0.0 CPUs] (ramping: ${"long job name ".repeat(35).trimEnd()})`;
  const lent = "lent pool: actual room 2.2 of 12 [target 10.2 CPUs - busy 4.0 CPUs - ramp 4.0 CPUs - staged borrowers 0.0 CPUs]";
  const why = `needs 8; ${tests}; ${lent}`;
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: why, short: "needs 8", why }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  const reason = screen.getByText("Tests pool: 3 CPUs free");
  fireEvent.click(reason);
  expect(reason.closest("details")?.open).toBe(true);
  expect(within(reason.closest("details")!).getByText(why).className).not.toContain("truncate");
});

test("queue_hold_precedes_a_stale_resource_sentence", () => {
  const short = "needs 8 CPUs; 0 free of 16 general";
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "CPUs", short, why: `full: ${short}` }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} queueHeld />);
  const sentence = within(document.querySelector<HTMLElement>('[data-job="wait1"]')!).getByText("queue held");
  expect(sentence.getAttribute("title")).toBe(`queue held; full: ${short}`);
});

test("queue_retains_non_resource_causes_with_the_real_waiting_sentence", () => {
  const short = "#2 of 2, behind 0 jobs of higher priority";
  const hosts = [{ host: "host", waiting: [
    { id: "wait1", waiting_for: "admission", short, why: short },
    { id: "wait2", waiting_for: "disk space", short, why: short },
    { id: "wait3", waiting_for: "hold", short, why: short },
  ] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  for (const cause of ["admission", "disk space", "held: the fix"]) {
    const sentence = screen.getByText(cause);
    expect(sentence.getAttribute("title")).toBe(`${cause}; ${short}`);
  }
});

test("queue_keeps_an_unavailable_estimate_in_the_tooltip", () => {
  const short = "needs 8 CPUs; — no cap and fewer than three durations";
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "CPUs", short, why: short }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  expect(screen.getByText("needs 8 CPUs").title).toBe(short);
});

test("a_container_waiting_for_general_cpus_says_so_in_the_queue", () => {
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "general CPUs" }] }] as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  expect(screen.getByText("for general CPUs")).toBeTruthy();
});

test("a_container_waiting_on_multiple_hosts_names_each_host_in_the_tooltip", () => {
  const hosts = ["host", "mac"].map((host) => ({ host, waiting: [{ id: "wait1", waiting_for: "general CPUs" }] })) as unknown as Host[];
  render(<Queue jobs={JOBS} hosts={hosts} pending={false} />);
  expect(screen.getByText("for general CPUs").title).toBe("general CPUs on host; general CPUs on mac");
});

test("every_queued_job_waits_for_the_queue_hold_first", () => {
  const hosts = [{ host: "host", waiting: [{ id: "wait1", waiting_for: "memory" }, { id: "wait2", waiting_for: "CPUs" }] }] as unknown as Host[];
  const view = (held: boolean) => (
    <Queue jobs={JOBS} hosts={hosts} pending={false} queueHeld={held} />
  );
  const { rerender } = render(view(false));
  expect(screen.getByText("for memory")).toBeTruthy();
  rerender(view(true));
  // A memory or CPU wait does not hide it; a job held by itself keeps its own reason.
  expect(screen.getAllByText("queue held")).toHaveLength(2);
  expect(screen.queryByText("for memory")).toBeNull();
  expect(screen.queryByText("for CPUs")).toBeNull();
  expect(screen.getByText("held: the fix", { selector: "summary" })).toBeTruthy();
});

test("a job's hold reason is whole, cut to one line by style, and opens even with nothing more to say", () => {
  const hold = "wait until the memory fix is deployed to host";
  const jobs = [{ ...JOBS.find((j) => j.id === "wait3")!, hold }];
  render(<Queue jobs={jobs} hosts={[]} pending={false} />);
  const summary = screen.getByText(`held: ${hold}`, { selector: "summary" });
  expect(summary.className).toContain("truncate");
  expect(summary.getAttribute("title")).toBe(`held: ${hold}`);
  expect(summary.nextElementSibling?.textContent).toBe(`held: ${hold}`);
});

test("the_hosts_page_marks_every_host_while_the_queue_is_held", () => {
  const hosts = ["host", "mac"].map((name) => ({ host: name, tla_cpus: [], general_cpus: [0], free_memory_mib: 1024, cpus: [{ id: 0, job: null, borrowed: false }], waiting: [] }) as Host);
  const view = (held: boolean) => (
    <QueryClientProvider client={new QueryClient()}>
      <Hosts hosts={hosts} jobs={JOBS} queueHeld={held} />
    </QueryClientProvider>
  );
  const { rerender } = render(view(false));
  expect(screen.queryByText("queue held: no new jobs")).toBeNull();
  rerender(view(true));
  for (const name of ["host", "mac"]) {
    expect(within(screen.getByRole("region", { name })).getByText("queue held: no new jobs")).toBeTruthy();
  }
});

test("the_banner_shows_when_the_hosts_are_idle_and_each_running_job_against_its_cap", async () => {
  status.mockResolvedValue({ recovering: null, queue_hold: HOLD });
  render(app());
  const banner = await screen.findByRole("status");
  await waitFor(() => expect(banner.textContent).toContain("Hosts idle within 40m00s"));
  const rows = within(banner).getAllByRole("listitem").map((row) => row.textContent);
  expect(rows).toEqual(["cargo test on host: 5m00s of 45m00s, 40m00s left", "lint on host: 55m00s of 1h00m, 5m00s left"]);
});

test("the_banner_says_a_restart_is_safe_when_nothing_runs_and_says_nothing_until_it_knows", async () => {
  status.mockResolvedValue({ recovering: null, queue_hold: HOLD });
  queue.mockResolvedValue({ queue_hold: HOLD, drain: { jobs: [], idle_in_s: 0 } });
  render(app());
  expect((await screen.findByRole("status")).textContent).not.toContain("Hosts idle");
  await waitFor(() => expect(screen.getByRole("status").textContent).toContain("Nothing is running: a restart loses no job."));
});

test("a_free_queue_does_not_ask_for_the_drain", async () => {
  render(app());
  await waitFor(() => expect(status).toHaveBeenCalled());
  expect(queue).not.toHaveBeenCalled();
});

test("a_drain_asked_for_under_an_earlier_hold_is_not_shown_under_a_later_one", async () => {
  status.mockResolvedValue({ recovering: null, queue_hold: HOLD });
  // What the page kept from a hold that was released and set again since.
  queue.mockResolvedValue({ queue_hold: { since: new Date(SINCE - 60_000).toISOString(), reason: "" }, drain: DRAIN });
  render(app());
  const banner = await screen.findByRole("status");
  await waitFor(() => expect(queue).toHaveBeenCalled());
  expect(banner.textContent).not.toContain("Hosts idle");
  expect(within(banner).queryAllByRole("listitem")).toHaveLength(0);
});
