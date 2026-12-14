// @vitest-environment jsdom
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Front } from "../src/pages/Front";
import { Hosts } from "../src/pages/Hosts";
import { Running } from "../src/components/Running";
import { Queue, StateBadge } from "../src/components/Queue";
import { api, type Host, type Job, type JobDetail } from "../src/api/api";

const job = (id: string, name: string, kind: Job["kind"], over: Partial<Job> = {}): Job => ({
  id, name, kind, state: "running", outcome: null, priority: 50, source: { project: "wrq", worktree: "/w/one" }, host: "pve", cpus: 4, cpu_ids: [], mem_gib: 8,
  queued_s_ago: 0, elapsed_s: 0, position: null, lines: 0, live: true, note: null, hold: null, pause_requested: false, ...over,
});
const LONG = "a".repeat(64);
const hosts = (host: Host, more: Job[] = []) => (
  <QueryClientProvider client={new QueryClient()}>
    <Hosts hosts={[host]} jobs={[...JOBS, ...more]} />
  </QueryClientProvider>
);
const cpus = (ids: number[], j: string | null, borrowed = false) => ids.map((id) => ({ id, job: j, borrowed }));
const range = (a: number, b: number) => Array.from({ length: b - a + 1 }, (_, i) => a + i);
const host = (over: Partial<Host>): Host => ({ host: "pve", tla_cpus: [], general_cpus: [0], free_memory_mib: 1024, cpus: cpus([0], null), waiting: [], ...over });

test("Hosts reports a configured GitHub forge by name without implying it polls", () => {
  render(hosts(host({ forge_status: { cloud: "github: configured, polling not built" } })));
  expect(screen.getByText("cloud — github: configured, polling not built")).toBeTruthy();
});

test("Hosts marks only freeze-ready jobs", () => {
  const marked = job("marked", "marked job", "container", { freeze_ready: true });
  const unmarked = job("unmarked", "unmarked job", "container");
  render(hosts(host({ general_cpus: [0, 1], cpus: [...cpus([0], marked.id), ...cpus([1], unmarked.id)] }), [marked, unmarked]));
  expect(screen.getAllByText("freeze-ready")).toHaveLength(1);
  expect(screen.getByText("freeze-ready").closest("tr")?.textContent).toContain("marked job");
});

test("Hosts shows image counts and the sweep, with a marker only above the limit", () => {
  const image_report = { count: 300, wrq_count: 250, total_bytes: 2 ** 30, count_warn: 300, warn: false, sweep_ms: 1000, removed: 12, kept: {} };
  const view = render(hosts(host({ image_report })));
  expect(screen.getByText("300 images (250 wrq-produced), 1.0 GiB estimated")).toBeTruthy();
  expect(screen.getByText(/Last sweep: .*removed 12/)).toBeTruthy();
  expect(screen.queryByText(/image count exceeds/)).toBeNull();
  view.rerender(hosts(host({ image_report: { ...image_report, count: 301, warn: true, removed: 0, kept: { "used by a container": 301 } } })));
  expect(screen.getByText("image count exceeds 300")).toBeTruthy();
  expect(screen.getByText("kept 301: used by a container")).toBeTruthy();
  expect(screen.queryByText(/dangling|consecutive sweeps/)).toBeNull();
  view.rerender(hosts(host({ image_report: { ...image_report, count: 301, warn: true, removed: 0, dangling: 17, no_progress_passes: 3 } })));
  expect(screen.getByText("17 dangling")).toBeTruthy();
  expect(screen.getByText("image count exceeds 300; no removals in 3 consecutive sweeps")).toBeTruthy();
});

const JOBS = [
  job(LONG, "big-check", "tla", { size: "big", cpus: 16, mem_gib: 45, elapsed_s: 125 }),
  job("b".repeat(64), "other", "container", { cpus: 4, mem_gib: 1.5, elapsed_s: 5, source: { project: "ruex", worktree: "/w/two" } }),
  job("c".repeat(64), "borrower", "quint", { size: "small", pause_requested: true, elapsed_s: 61 }),
  job("d".repeat(64), "queued-one", "quint", { state: "queued", size: "medium", cpus: 8, mem_gib: 12, queued_s_ago: 185 }),
  job("e".repeat(64), "sizeless", "tla", { state: "queued", queued_s_ago: 9 }),
];
/** A TLA or Quint job's detail: the running time across resumes and the size's cap, which only the detail has. */
const detail = (id: string, running_s: number, cap_s: number) => ({ ...JOBS.find((j) => j.id === id)!, tla: { running_s, cap_s, levels: [], progress: null, estimate_note: null, coarse: false, probe: null } }) as unknown as JobDetail;

beforeEach(() => {
  vi.spyOn(api, "job").mockImplementation(async (id) => {
    if (id === LONG) return detail(id, 725, 3600);
    if (id === "c".repeat(64)) return detail(id, 1700, 1800);
    throw new Error(`no detail for ${id}`);
  });
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

/** The text of the cells of one row, in order. */
const cells = (tr: Element) => [...tr.children].map((td) => td.textContent);

test("hosts group lent CPUs and identify borrowers", () => {
  const h = host({ tla_cpus: [4, 5], cpus: cpus([4, 5], null), tests_pool: { cpus: [16], size: 1, used: 0, jobs: [], load: null }, lent_pool: { cpus: [4, 5], size: 2, used: 1, jobs: [{ id: "b".repeat(64), cpus: 1 }], load: { avg10: 40, avg60: 20, max_cpu_avg10: 60 } } });
  const ci = job("b".repeat(64), "check", "container", { forgejo: { forge: "forgejo", project: "sergey/wrq", workflow_id: "verify.yml", commit: null, run: null, ref: null, run_url: null } });
  render(hosts(h, [ci]));
  const row = within(screen.getByText("check").closest("tr")!);
  expect(row.getByText("Workflow: verify.yml")).toBeTruthy();
  expect(row.getByLabelText("lent pool")).toBeTruthy();
  expect(screen.getByText(/lent pool 4–5/)).toBeTruthy();
  expect(screen.getByText(/CI jobs use the tests pool first/)).toBeTruthy();
  expect(screen.getByText("load unknown")).toBeTruthy();
  expect(screen.getByText("load 40% (10 s) · 20% (60 s) · busiest 60% (10 s)")).toBeTruthy();
  expect(document.querySelectorAll("tr.cpu-run")).toHaveLength(0);
});

test("hosts show server disk write text and warn styling", () => {
  const text = "disk nvme0n1: written today 6.1 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h 3.4 TB, level warn";
  render(hosts(host({ disk_writes: { device: "nvme0n1", text, level: "warn" } } as Partial<Host>)));
  expect(screen.getByText(text)).toBeTruthy();
  expect(screen.getByText("ALERT")).toBeTruthy();
  cleanup();
  render(hosts(host({ disk_writes: { device: "nvme0n1", text: "disk nvme0n1: written today unknown, level unknown", level: null } } as Partial<Host>)));
  expect(screen.getByText("disk nvme0n1: written today unknown, level unknown")).toBeTruthy();
  expect(screen.queryByText("ALERT")).toBeNull();
  cleanup();
  render(hosts(host({ disk_writes: { device: "nvme0n1", text: "disk nvme0n1: written today 1.2 TB (approx., from the sampled hours), level ok", level: "ok" } } as Partial<Host>)));
  expect(screen.getByText("disk nvme0n1: written today 1.2 TB (approx., from the sampled hours), level ok")).toBeTruthy();
  expect(screen.queryByText("ALERT")).toBeNull();
  cleanup();
  render(hosts(host({})));
  expect(screen.getByText("disk: not configured")).toBeTruthy();
});

test("host topology shows the reported kinds and siblings by CPU set", () => {
  const h = host({
    tla_cpus: [4, 5], general_cpus: [16], cpus: cpus([4, 5, 16], null),
    topology_source: "sysfs", topology: [
      { id: 0, kind: "performance", core_id: 0, siblings: [0, 1] },
      { id: 4, kind: "performance", core_id: 2, siblings: [4, 5] },
      { id: 5, kind: "performance", core_id: 2, siblings: [4, 5] },
      { id: 16, kind: "efficiency", core_id: 16, siblings: [16] },
    ],
  } as Partial<Host>);
  render(hosts(h));
  expect(within(screen.getByRole("heading", { name: "tla" }).parentElement!).getByText("CPU 4 · performance · siblings 4, 5")).toBeTruthy();
  expect(within(screen.getByRole("heading", { name: "general" }).parentElement!).getByText("CPU 16 · efficiency · siblings 16")).toBeTruthy();
  expect(within(screen.getByRole("heading", { name: "reserve" }).parentElement!).getByText("CPU 0 · performance · siblings 0, 1")).toBeTruthy();
  expect(screen.getByText("CPU topology · sysfs")).toBeTruthy();
});

test("host topology handles unknown and bounded reports", () => {
  render(hosts(host({ topology_source: "unknown", topology: [{ id: 0, kind: "unknown", core_id: null, siblings: [] }] })));
  expect(screen.getByText("CPU 0 · unknown · siblings unknown")).toBeTruthy();
  cleanup();
  render(hosts(host({})));
  expect(screen.getByText("CPU topology unavailable")).toBeTruthy();
  cleanup();
  const topology = Array.from({ length: 65 }, (_, id) => ({ id, kind: "x".repeat(50), core_id: id, siblings: range(0, 9) }));
  render(hosts(host({ general_cpus: range(0, 64), topology })));
  expect(screen.getByText(`CPU 0 · ${"x".repeat(32)} · siblings 0, 1, 2, 3, 4, 5, 6, 7 …`)).toBeTruthy();
  expect(screen.getByText(`CPU 64 · ${"x".repeat(32)} · siblings 0, 1, 2, 3, 4, 5, 6, 7 …`)).toBeTruthy();
});

test("shows CPU allocations in id order, grouped by job, with every datum of each job", async () => {
  // The host lists its TLA CPUs first, as its config does; the page orders by id.
  const h = host({
    tla_cpus: range(16, 31), general_cpus: range(4, 15), free_memory_mib: 2048,
    cpus: [...cpus(range(16, 23), LONG), ...cpus(range(24, 27), "b".repeat(64)), ...cpus(range(28, 31), null), ...cpus(range(4, 7), null), ...cpus(range(8, 11), "c".repeat(64), true), ...cpus(range(12, 15), null)],
    waiting: [{ id: "d".repeat(64), waiting_for: "memory" }],
  });
  render(hosts(h));
  await screen.findByText("12m05s / 1h00m");
  const rows = [...document.querySelectorAll("tr.cpu-run")];
  // The main page's cell and the borrowing in the job column; what the job holds, its phase and its time in columns of their own.
  expect(rows.map(cells)).toEqual([
    ["4-7", "general", "free · 8 CPUs of general · 2.0 GiB memory", "", "", ""],
    ["8-11", "general", "wrq / borrower : w/one", "4 CPUs8.0 GiB", "pausing", "28m20s / 30m00s"],
    ["12-15", "general", "free · 8 CPUs of general · 2.0 GiB memory", "", "", ""],
    ["16-23", "tla", "wrq / big-check : w/one", "16 CPUs45.0 GiB", "", "12m05s / 1h00m"],
    ["24-27", "tla", "ruex / other : w/two50", "4 CPUs1.5 GiB", "", "5s"],
    ["28-31", "tla", "free · 4 CPUs of tla · 2.0 GiB memory", "", "", ""],
  ]);
  expect(screen.getByText("big-check").getAttribute("title")).toBe(LONG);
  expect(screen.queryByText(LONG)).toBeNull();
  expect(screen.getByText("untouchable 0-3")).toBeTruthy();
  expect(screen.getByText("memory 2.0 GiB free")).toBeTruthy();
});

test("hosts name the charge against the memory reserve", () => {
  render(hosts(host({ log_reserve_mib: 384 })));
  expect(screen.getByText("memory 1.0 GiB free · logs 384 MiB of the reserve")).toBeTruthy();
});

test("running rows show live writes, including unknown and zero", () => {
  const jobs = [job("known", "known", "container", { written_bytes: 100 * 1024 * 1024 }), job("zero", "zero", "container", { written_bytes: 0 }), job("unknown", "unknown", "container")];
  render(<QueryClientProvider client={new QueryClient()}><Running jobs={jobs} onChanged={() => {}} /></QueryClientProvider>);
  expect(screen.getByText(/disk 100 MiB/)).toBeTruthy();
  expect(screen.getByText(/disk 0 B/)).toBeTruthy();
  expect(screen.getByText(/disk —/)).toBeTruthy();
});

test("cleanup leaves Running and has no live CPU or job controls", () => {
  const cleaning = job("c".repeat(64), "finished-test", "container", { state: "stopping", cleaning_up: true, cpu_reading_reason: "sampler has not reported a recent reading" });
  render(<QueryClientProvider client={new QueryClient()}><Front jobs={[cleaning]} pending={false} onChanged={() => {}} /></QueryClientProvider>);
  expect(within(screen.getByRole("region", { name: "Running" })).getByText("Nothing is running")).toBeTruthy();
  const card = within(screen.getByRole("region", { name: "Cleaning up" }));
  expect(card.getByText("finished-test")).toBeTruthy();
  expect(card.queryByText(/no reading/)).toBeNull();
  expect(card.queryByRole("button", { name: "Cancel" })).toBeNull();
});

test("the running row prints the server's CPU rounding clause", () => {
  const rounded = job("rounded", "gate", "container", { cpu_rounding: "asked 3 CPUs, got 4: whole cores" } as Partial<Job>);
  render(<QueryClientProvider client={new QueryClient()}><Running jobs={[rounded]} onChanged={() => {}} /></QueryClientProvider>);
  expect(screen.getByText("asked 3 CPUs, got 4: whole cores")).toBeTruthy();
});

test("hosts show the sampled container count beside a job's resources", () => {
  const id = "ci-count";
  const ci = job(id, "ci", "container", { container_count: 3 } as Partial<Job>);
  render(hosts(host({ general_cpus: [0], cpus: cpus([0], id) }), [ci]));
  expect(screen.getByText("Usage: 3 containers")).toBeTruthy();
  cleanup();
  render(hosts(host({ general_cpus: [0], cpus: cpus([0], id) }), [{ ...ci, container_count: 1 } as Job]));
  expect(screen.getByText("Usage: 1 container")).toBeTruthy();
  cleanup();
  render(hosts(host({ general_cpus: [0], cpus: cpus([0], id) }), [{ ...ci, container_count: null } as Job]));
  expect(screen.queryByText(/Usage:.*container/)).toBeNull();
});

test("the sampled count appears once for split jobs and in the tests pool", () => {
  const id = "ci-count";
  const ci = job(id, "ci", "container", { container_count: 3 });
  render(hosts(host({ general_cpus: [0, 1, 2], cpus: [...cpus([0, 2], id), ...cpus([1], null)] }), [ci]));
  expect(screen.getAllByText("Usage: 3 containers")).toHaveLength(1);
  cleanup();
  render(hosts(host({ general_cpus: [0], cpus: cpus([0], null), tests_pool: { cpus: [0], size: 1, used: 1, jobs: [{ id, cpus: 1 }], load: null } }), [ci]));
  expect(screen.getByText("Usage: 3 containers")).toBeTruthy();
});

test("red marks only a cap about to be reached", async () => {
  render(hosts(host({ tla_cpus: range(16, 23), cpus: [...cpus(range(16, 19), LONG), ...cpus(range(20, 23), "c".repeat(64))] })));
  await screen.findByText("28m20s / 30m00s");
  expect(screen.getByText("28m20s / 30m00s").className).toContain("text-red-");
  expect(screen.getByText("12m05s / 1h00m").className).not.toContain("red");
  expect(document.querySelector("tr.cpu-run")!.innerHTML).not.toMatch(/red/);
});

test("a TLA job whose size is missing says so in neutral words, and a container job shows no size at all", () => {
  render(hosts(host({ tla_cpus: [0], general_cpus: [1], cpus: [...cpus([0], "e".repeat(64)), ...cpus([1], "b".repeat(64))], waiting: [{ id: "e".repeat(64), waiting_for: "CPUs" }] })));
  const rows = [...document.querySelectorAll("tr.cpu-run")] as HTMLElement[];
  expect(within(rows[0]!).getByRole("button", { name: "size unknown" }).className).toContain("text-zinc-700");
  expect(within(rows[1]!).queryByText(/size/)).toBeNull();
  expect(screen.queryByText("no size")).toBeNull();
});

/** The identity line of a job's cell, from the Running table. */
const runningCell = (j: Job) => {
  const { container } = render(<QueryClientProvider client={new QueryClient()}><Running jobs={[j]} onChanged={() => {}} /></QueryClientProvider>);
  const text = container.querySelector("tbody tr")!.children[0]!.textContent;
  cleanup();
  return text;
};

test("a job's Hosts rows and its Running row share the job identity, for a spec'd container job and a sized TLA job", () => {
  const container = job("b".repeat(64), "lease", "container", { spec: "lease", priority: 70, source: { project: "wrq", worktree: "/home/x/wrq/w1321-2" } });
  const tla = job(LONG, "big-check", "tla", { size: "big", priority: 50 });
  const runningText = [container, tla].map(runningCell);
  expect(runningText[0]).toContain("wrq / lease : wrq/w1321-2");
  expect(runningText[0]).toContain("70");
  expect(runningText[1]).toContain("TLA · big");
  render(hosts(host({
    tla_cpus: [1], general_cpus: [0], cpus: [...cpus([0], container.id), ...cpus([1], tla.id)],
    waiting: [{ id: container.id, waiting_for: "CPUs" }, { id: tla.id, waiting_for: "memory" }],
  }), [container, tla]));
  const region = screen.getByRole("region", { name: "pve" });
  const running = [...region.querySelectorAll("tr.cpu-run")].map((tr) => tr.children[2]!.textContent);
  const waiting = [...region.querySelectorAll("table")[1]!.querySelectorAll("tbody tr")].map((tr) => tr.children[0]!.textContent);
  expect(running).toEqual(waiting);
  expect(running[0]).toBe("wrq / lease : wrq/w1321-270");
  expect(screen.queryByText("no size")).toBeNull();
});

test("Queue and Hosts name a remote build but keep the local resource blocker", () => {
  const build = "building image (1 m)";
  const remote = job("remote", "remote-job", "container", { state: "queued", position: 1, build_waiting: build });
  const local = job("local", "local-job", "container", { state: "queued", position: 1, build_waiting: build });
  for (const [queued, reason, summary] of [[remote, build, "building image: 1m"], [local, "memory (1 GiB needed)", "memory (1 GiB needed)"]] as const) {
    const record = host({ waiting: [{ id: queued.id, waiting_for: reason, why: reason }] });
    const queue = render(<Queue jobs={[queued]} hosts={[record]} pending={false} />);
    const cause = within(queue.container).getByText(summary);
    if (summary !== reason) expect(cause.title).toBe(reason);
    queue.unmount();
    const ledger = render(hosts(record, [queued]));
    expect(within(ledger.container).getByText(reason)).toBeTruthy();
    ledger.unmount();
  }
});

test("hosts_waiting_sentence_uses_server_text_with_the_full_title", () => {
  const short = "needs 8 CPUs; 0 free of 16 general; expected start in about 6m20s";
  const why = `#1 of 1; ${short}; assumes interchangeable CPUs; ignores lending, shares and holds`;
  render(hosts(host({ waiting: [{ id: "d".repeat(64), waiting_for: "CPUs", short, why }] } as Host)));
  const sentence = screen.getByText(short);
  expect(sentence.getAttribute("title")).toBe(why);
  expect(sentence.className).toContain("truncate");
  expect(screen.getByText("waited 3m05s")).toBeTruthy();
});

test("hosts_retain_non_resource_causes_with_the_real_waiting_sentence", () => {
  const short = "#2 of 2, behind 0 jobs of higher priority";
  const wait = (id: string, waiting_for: string) => ({ id: id.repeat(64), waiting_for, short, why: short });
  render(hosts(host({ waiting: [wait("d", "admission"), wait("e", "disk space"), wait("f", "hold"), wait("g", "earlier queued job")] })));
  for (const cause of ["next in line, being admitted", "disk space", "held by the owner", "earlier queued job"]) {
    const sentence = screen.getByText(`${cause}; ${short}`);
    expect(sentence.getAttribute("title")).toBe(`${cause}; ${short}`);
  }
});

test("a waiting job shows its size, kind, source, how long it waited and what it waits for in words", () => {
  const queued = (letter: string, name: string, over: Partial<Job> = {}) => job(letter.repeat(64), name, "tla", { state: "queued", size: "small", queued_s_ago: 9, ...over });
  const more = [queued("f", "needs-disk"), queued("g", "held-one"), queued("h", "next-up", { kind: "quint", size: "medium", queued_s_ago: 185 }), queued("i", "no-reason", { size: undefined })];
  const wait = (id: string, waiting_for: string | null) => ({ id: id.repeat(64), waiting_for });
  render(hosts(host({
    tla_cpus: range(0, 15), general_cpus: [], free_memory_mib: 12 * 1024, cpus: cpus(range(0, 15), "b".repeat(64)),
    waiting: [wait("d", "CPUs"), wait("e", "memory"), wait("f", "disk space"), wait("g", "hold"), wait("h", "earlier queued job"), wait("i", null), wait("x", "CPUs")],
  }), more));
  const waiting = [...screen.getByRole("region", { name: "pve" }).querySelectorAll("table")[1]!.querySelectorAll("tbody tr")];
  expect(waiting.map(cells)).toEqual([
    ["wrq / queued-one : w/one", "8 CPUs of tla (16 of 16 held)waited 3m05s"],
    ["wrq / sizeless : w/one", "8.0 GiB of memory (12.0 GiB free)waited 9s"],
    ["wrq / needs-disk : w/one", "disk spacewaited 9s"],
    ["wrq / held-one : w/one", "held by the ownerwaited 9s"],
    ["wrq / next-up : w/one", "earlier queued jobwaited 3m05s"],
    ["wrq / no-reason : w/one", "no reason reportedwaited 9s"],
    ["x".repeat(12), "not enough free CPUs"],
  ]);
});

test("a job whose CPU ids are not consecutive gets a row per run, and an empty queue says so", () => {
  render(hosts(host({ general_cpus: [0, 1, 2], cpus: [{ id: 0, job: "x", borrowed: false }, { id: 1, job: null, borrowed: false }, { id: 2, job: "x", borrowed: false }] })));
  expect([...document.querySelectorAll("tr.cpu-run")].map((tr) => cells(tr).join("|"))).toEqual(["0|general|x|||", "1|general|free · 1 CPU of general · 1.0 GiB memory|||", "2|general|x|||"]);
  expect(screen.getByText("No queued jobs.")).toBeTruthy();
  expect(screen.queryByText(/untouchable/)).toBeNull();
});

test("a host shows the free space of its disk and says when it is under the floor", () => {
  const disk = (free: number, short: boolean) => ({ filesystem: "/dev/mapper/pve-podman", free_bytes: free * 2 ** 30, total_bytes: 590 * 2 ** 30, floor_bytes: 59 * 2 ** 30, short });
  render(hosts(host({ disk: [disk(300, false)] })));
  expect(screen.getByText("disk 300.0 GiB free")).toBeTruthy();
  expect(screen.queryByText(/floor/)).toBeNull();
  cleanup();
  render(hosts(host({ disk: [disk(12.5, true)] })));
  expect(screen.getByText("disk 12.5 GiB free")).toBeTruthy();
  expect(screen.getByText("below the 59.0 GiB floor: no new jobs")).toBeTruthy();
  cleanup();
  render(hosts(host({})));
  expect(screen.getByText("disk: not configured")).toBeTruthy();
  expect(screen.queryByText(/^disk .* GiB free$/)).toBeNull();
});

/** The phase cell of a one-CPU host row holding `j`. */
const phaseCell = (j: Job) => {
  render(hosts(host({ cpus: cpus([0], j.id) }), [j]));
  return document.querySelector("tr.cpu-run")!.children[4]!;
};

test("a container job that is stopping says stopping, with the time it has been stopping, in the warning colour past a minute", () => {
  const cell = phaseCell(job("f".repeat(64), "gate", "container", { state: "stopping", stopping_s: 5220 }));
  expect(cell.textContent).toBe("stopping1h27m");
  expect(within(cell as HTMLElement).getByText("1h27m").className).toContain("amber");
  cleanup();
  const fresh = phaseCell(job("f".repeat(64), "gate", "container", { state: "stopping", stopping_s: 30 }));
  expect(fresh.textContent).toBe("stopping30s");
  expect(within(fresh as HTMLElement).getByText("30s").className).not.toContain("amber");
});

test("a quint job with a pause requested says pausing, and one being cancelled says stopping", () => {
  expect(phaseCell(job("f".repeat(64), "check", "quint", { pause_requested: true })).textContent).toBe("pausing");
  cleanup();
  expect(phaseCell(job("f".repeat(64), "check", "quint", { state: "stopping", stopping_s: 90 })).textContent).toBe("stopping1m30s");
});

test("the job page's state badge says stopping for a container job and pausing for a quint job with a pause requested", () => {
  const word = (j: Job) => {
    const { container } = render(<StateBadge job={j} />);
    const text = container.textContent;
    cleanup();
    return text;
  };
  expect(word(job("f".repeat(64), "gate", "container", { state: "stopping" }))).toBe("stopping");
  expect(word(job("f".repeat(64), "gate", "container", { pause_requested: true }))).toBe("running");
  expect(word(job("f".repeat(64), "check", "quint", { pause_requested: true }))).toBe("pausing");
});

test("a job split over several rows says what each row holds and, on its first row, what the whole job holds", async () => {
  // The Hosts page of 2026-11-21: one 8-CPU job in four pieces (6-9, 16, 19-20, 22), another in two (4-5, 10-15).
  const A = "a".repeat(64);
  const B = "b".repeat(64);
  const h = host({
    tla_cpus: range(4, 15), general_cpus: range(16, 31),
    cpus: [...cpus([4, 5, ...range(10, 15)], B), ...cpus(range(6, 9), A), ...cpus([16, 19, 20, 22], A, true), ...cpus([17, 18, 21], null)],
  });
  render(hosts(h, [job(A, "membership", "quint", { cpus: 8, mem_gib: 30 }), job(B, "membership", "quint", { cpus: 8, mem_gib: 30 })]));
  await screen.findAllByText("of 8 CPUs 30.0 GiB, ids 4–5, 10–15");
  const splitBadge = screen.getAllByRole("button", { name: "split over 4 pieces: ids 6-9, 16, 19-20, 22" })[0]!;
  fireEvent.focus(splitBadge);
  expect(screen.getByRole("tooltip").textContent).toBe("split over 4 pieces: ids 6-9, 16, 19-20, 22");
  fireEvent.blur(splitBadge);
  const lentBadge = screen.getAllByRole("button", { name: "borrowed from general" })[0]!;
  fireEvent.mouseEnter(lentBadge);
  expect(screen.getByRole("tooltip").textContent).toBe("borrowed from general");
  fireEvent.mouseLeave(lentBadge);
  const rows = [...document.querySelectorAll("tr.cpu-run")].map((tr) => ({ ids: tr.children[0]!.textContent, holds: tr.children[3]!.textContent, badges: !!tr.children[2]!.querySelector('[aria-label^="split over "]') }));
  expect(rows).toEqual([
    { ids: "4-5", holds: "2 CPUs hereof 8 CPUs 30.0 GiB, ids 4–5, 10–15", badges: true },
    { ids: "6-9", holds: "4 CPUs hereof 8 CPUs 30.0 GiB, ids 6–9, 16, 19–20, 22", badges: true },
    { ids: "10-15", holds: "6 CPUs here", badges: true },
    { ids: "16", holds: "1 CPU here", badges: true },
    { ids: "17-18", holds: "", badges: false },
    { ids: "19-20", holds: "2 CPUs here", badges: true },
    { ids: "21", holds: "", badges: false },
    { ids: "22", holds: "1 CPU here", badges: true },
  ]);
});

test("a borrower whose ids run on from its home into the other set takes two rows but is not split", () => {
  const C = "f".repeat(64);
  const h = host({ tla_cpus: range(4, 7), general_cpus: range(8, 11), cpus: [...cpus(range(4, 7), C), ...cpus(range(8, 11), C, true)] });
  render(hosts(h, [job(C, "gate", "container", { cpus: 8, mem_gib: 3 })]));
  const rows = [...document.querySelectorAll("tr.cpu-run")];
  expect(rows.map((tr) => tr.children[3]!.textContent)).toEqual(["4 CPUs hereof 8 CPUs 3.0 GiB, ids 4–11", "4 CPUs here"]);
  expect(rows.some((tr) => tr.querySelector('[aria-label^="split over "]'))).toBe(false);
});

test("a tests pool is one block with declared CPUs and its jobs, not a row per CPU", () => {
  const B = "b".repeat(64);
  const h = host({
    tla_cpus: range(4, 7), general_cpus: range(16, 31), cpus: [...cpus(range(4, 7), null), ...cpus(range(16, 31), null)],
    tests_pool: { cpus: range(16, 31), size: 16, used: 4, jobs: [{ id: B, cpus: 4 }], load: null },
  });
  render(hosts(h));
  // The TLA CPUs keep their rows; the pool's 16 CPUs make none.
  expect([...document.querySelectorAll("tr.cpu-run")].map((tr) => tr.children[0]!.textContent)).toEqual(["4-7"]);
  const blocks = [...document.querySelectorAll("tr.pool-block")];
  expect(blocks).toHaveLength(1);
  expect(blocks[0]!.textContent).toContain("tests pool 16–31: 4 of 16 CPUs declared · 0 overbooked");
  const jobs = [...document.querySelectorAll("tr.pool-job")];
  expect(jobs.map((tr) => tr.children[3]!.textContent)).toEqual(["limit 4 CPUs1.5 GiB"]);
  expect(jobs[0]!.textContent).toContain("other");
});

test("a container waiting for general CPUs says so on the Hosts page", () => {
  const D = "d".repeat(64);
  const h = host({ waiting: [{ id: D, waiting_for: "general CPUs" }] });
  render(hosts(h, [job(D, "gate", "container", { state: "queued", cpus: 1 })]));
  expect(screen.getByText("waiting for general CPUs")).toBeTruthy();
});

test("a limited tests pool says each job's quota, and a job waiting for it shows the ledger's words on how much of it is admitted", () => {
  const B = "b".repeat(64);
  const D = "d".repeat(64);
  const h = host({
    general_cpus: range(16, 31), cpus: cpus(range(16, 31), null), waiting: [{ id: D, waiting_for: "the tests pool (12 of 16 CPUs admitted)" }],
    tests_pool: { cpus: range(16, 31), size: 16, used: 12, jobs: [{ id: B, cpus: 12 }], load: null },
  });
  render(hosts(h, [job(D, "wide", "container", { state: "queued", cpus: 8 })]));
  expect(document.querySelector("tr.pool-job")!.children[3]!.textContent).toContain("limit 12 CPUs");
  expect(screen.getByText("the tests pool (12 of 16 CPUs admitted)")).toBeTruthy();
});
