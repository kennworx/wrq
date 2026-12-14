// @vitest-environment jsdom
// A container job has one quota for all its containers (#315): the page's meters add them up, say so
// when the job has sidecars, and name the quota and the largest container when the quota was passed.
import { afterEach, expect, test, vi } from "vite-plus/test";
import { cleanup, render, screen, within } from "@testing-library/react";
import { JobPage } from "../src/pages/JobPage";
import type { JobDetail } from "../src/api/api";

vi.mock("@tanstack/react-query", () => ({ useQuery: () => ({ data: currentJob, dataUpdatedAt: 0 }) }));
vi.mock("../src/components/LogViewer", () => ({ LogViewer: () => null }));
let currentJob: JobDetail;
afterEach(cleanup);

const container = (over: Partial<JobDetail>) =>
  ({ id: "job", attempt_number: 1, name: "gate", kind: "container", state: "running", outcome: null, source: { project: "p", worktree: "w" }, host: "h", priority: 1, hold: null, pause_requested: false, elapsed_s: 0, queued_s_ago: 0, steps: [], series: [], cpus: 8, mem_gib: 8, peak_mem_gib: 0, last_output_s_ago: null, service: "job", sidecars: ["db", "cache"], ...over }) as unknown as JobDetail;

test("a_job_with_sidecars_says_its_containers_share_one_quota_and_the_meters_add_them_up", () => {
  currentJob = container({ series: [{ t: 0, cpu: 1, mem_gib: 2 }] });
  render(<JobPage id="job" />);
  expect(screen.getByText(/One quota: job and its sidecars \(db, cache\) share these CPUs and this memory/)).toBeTruthy();
  expect(screen.getAllByText(/of 8/)).toHaveLength(2); // one CPU meter and one memory meter, not one per container
  cleanup();
  currentJob = container({ sidecars: [] });
  render(<JobPage id="job" />);
  expect(screen.queryByText(/One quota/)).toBeNull();
});

test("a job page does not show a stale CPU value", () => {
  currentJob = container({ elapsed_s: 60, cpu_reading_reason: "container listing failed", series: [{ t: 5, cpu: 0, mem_gib: 2 }] });
  render(<JobPage id="job" />);
  expect(screen.getByText("no reading, last 55 s ago: container listing failed")).toBeTruthy();
  expect(screen.queryByRole("img", { name: /CPU over time/ })).toBeNull();
  expect(screen.getByRole("img", { name: /Memory over time/ })).toBeTruthy();
});

test("a queued job does not blame the sampler", () => {
  currentJob = container({ state: "queued" });
  render(<JobPage id="job" />);
  expect(screen.getByText("no reading")).toBeTruthy();
  expect(screen.queryByText(/sampler has not reported/)).toBeNull();
});

test("a CI borrower shows its current allocation until reclaim, then the move time and destination", () => {
  const ci = container({ forgejo: { forge: "forgejo", project: "p", commit: null, run: null, ref: null, run_url: null } });
  for (const [lent_placement, label] of [["pending", "pending"], ["lent", "confirmed on lent TLA CPUs"], ["unknown", "unknown"]] as const) {
    currentJob = { ...ci, live: true, pool_lent: true, lent_placement } as JobDetail;
    render(<JobPage id="job" />);
    expect(screen.getByText("CPU reservation: lent pool")).toBeTruthy();
    expect(screen.getByText(`CPU placement: ${label}`)).toBeTruthy();
    cleanup();
  }
  const at_ms = 12345;
  currentJob = { ...ci, lent_move: { at_ms, cpu_ids: [16, 17] } };
  render(<JobPage id="job" />);
  expect(screen.queryByText(/CPU reservation: lent pool/)).toBeNull();
  expect(screen.getByText(`Lent pool moved at ${new Date(at_ms).toLocaleString()} to CPUs 16, 17`)).toBeTruthy();
});

test("a lent move names its time and destination, absent for old jobs", () => {
  currentJob = container({ lent_move: { at_ms: 12345, cpu_ids: [4, 5] } } as unknown as Partial<JobDetail>);
  render(<JobPage id="job" />);
  expect(screen.getByText(/moved.*4, 5/i)).toBeTruthy();
  cleanup();
  currentJob = container({});
  render(<JobPage id="job" />);
  expect(screen.queryByText(/moved.*CPU/i)).toBeNull();
});

test("ended_and_running_resources_show_written", () => {
  for (const [written_bytes, text] of [[1_610_612_736, "written 1.5 GiB"], [0, "written 0 B"], [undefined, "written —"]] as const) {
    currentJob = container({ state: "ended", written_bytes });
    render(<JobPage id="job" />);
    expect(screen.getByText(text)).toBeTruthy();
    cleanup();
  }
  currentJob = container({ written_bytes: 100 * 1024 * 1024 });
  render(<JobPage id="job" />);
  expect(screen.getByText("written 100 MiB")).toBeTruthy();
});

test("running and ended resources show each container's observed writes", () => {
  for (const state of ["running", "ended"] as const) {
    currentJob = container({ state, container_written_bytes: { "project-job-1": 104_857_600, "project-db-1": 0 } });
    render(<JobPage id="job" />);
    expect(screen.getByText("project-job-1: written 100 MiB")).toBeTruthy();
    expect(screen.getByText("project-db-1: written 0 B")).toBeTruthy();
    cleanup();
  }
});

test("resource charts pair a custom runtime name with its writes and keep write-only rows", () => {
  const database = { anon_mib: 512, file_mib: 256, active_file_mib: 128, current_mib: 900, container_name: "database-custom" };
  currentJob = container({
    series: [
      { t: 1, cpu: 1, mem_gib: 1, containers: { db: { anon_mib: 256, file_mib: 256, active_file_mib: 128, current_mib: 700 } } },
      { t: 2, cpu: 1, mem_gib: 1, containers: { db: database } },
    ],
    container_written_bytes: { "database-custom": 7 * 1024 * 1024, "write-only": 0 },
  });
  render(<JobPage id="job" />);
  const db = within(screen.getByRole("group", { name: "database-custom" }));
  expect(db.getByRole("img", { name: /database-custom.*memory/i }).querySelectorAll("rect")).toHaveLength(4);
  expect(screen.queryByRole("group", { name: "db" })).toBeNull();
  expect(db.getByText("written 7 MiB")).toBeTruthy();
  expect(screen.getByText("write-only: written 0 B")).toBeTruthy();
});

test("older memory samples stay under their service when runtime names disagree", () => {
  const memory = { anon_mib: 512, file_mib: 256, active_file_mib: 128, current_mib: 900 };
  currentJob = container({ series: [
    { t: 1, cpu: 1, mem_gib: 1, containers: { db: memory } },
    { t: 2, cpu: 1, mem_gib: 1, containers: { db: { ...memory, container_name: "db-first" } } },
    { t: 3, cpu: 1, mem_gib: 1, containers: { db: { ...memory, container_name: "db-replacement" } } },
  ] });
  render(<JobPage id="job" />);
  for (const name of ["db", "db-first", "db-replacement"]) {
    const chart = within(screen.getByRole("group", { name })).getByRole("img");
    expect(chart.querySelectorAll("rect")).toHaveLength(2);
  }
});

test("resources_say_how_many_containers_the_usage_covers", () => {
  currentJob = container({ container_count: 3 } as Partial<JobDetail>);
  render(<JobPage id="job" />);
  expect(screen.getByText("Usage: 3 containers")).toBeTruthy();
  cleanup();
  currentJob = container({ container_count: 1 } as Partial<JobDetail>);
  render(<JobPage id="job" />);
  expect(screen.getByText("Usage: 1 container")).toBeTruthy();
  cleanup();
  currentJob = container({ container_count: null } as Partial<JobDetail>);
  render(<JobPage id="job" />);
  expect(screen.queryByText(/Usage:.*container/)).toBeNull();
});

test("memory_split_graphs_show_each_container_and_skip_missing_samples", () => {
  currentJob = container({ series: [
    { t: 1, cpu: 1, mem_gib: 1, containers: { db: { anon_mib: 512, file_mib: 256, active_file_mib: 128, current_mib: 900 } } },
    { t: 2, cpu: 1, mem_gib: 1, containers: {} },
    { t: 3, cpu: 1, mem_gib: 1, containers: { job: { anon_mib: 1024, file_mib: 512, active_file_mib: 256, current_mib: 1800 } } },
  ] } as Partial<JobDetail>);
  render(<JobPage id="job" />);
  const db = screen.getByRole("img", { name: /db.*anonymous.*file cache/i });
  expect(db.querySelectorAll("rect")).toHaveLength(2); // only the first sample, not zero-valued gaps
  expect(screen.getByRole("img", { name: /job.*anonymous.*file cache/i })).toBeTruthy();
  expect(screen.getByText(/missing readings are gaps/i)).toBeTruthy();
  cleanup();
  currentJob = container({ state: "ended", series: [{ t: 1, cpu: 1, mem_gib: 1 }] });
  render(<JobPage id="job" />);
  expect(screen.queryByText(/missing readings are gaps/i)).toBeNull();
  expect(screen.getByRole("img", { name: /Memory over time/ })).toBeTruthy();
});

test("a_job_whose_containers_passed_the_quota_together_names_the_quota_and_the_largest", () => {
  const reason = "the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB; containers: `db` 5 GiB (anon 4 GiB, file 1 GiB, current 5 GiB), `job` 4 GiB (anon 3 GiB, file 1 GiB, current 4 GiB))";
  currentJob = container({ state: "ended", outcome: "oom", oom_reason: reason });
  render(<JobPage id="job" />);
  expect(screen.getByText(reason)).toBeTruthy();
  cleanup();
  currentJob = container({ state: "ended", outcome: "oom", oom_reason: null });
  render(<JobPage id="job" />);
  expect(screen.queryByText(/memory quota/)).toBeNull();
});
