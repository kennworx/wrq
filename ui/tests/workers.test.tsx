// @vitest-environment jsdom
// A TLC checkpoint fixes the engine's workers (#341): the page shows them against the CPUs, and the
// resume form offers no size for such a job and says how many workers the resumed run uses.
import { afterEach, expect, test, vi } from "vite-plus/test";
import { cleanup, render, screen } from "@testing-library/react";
import { JobPage } from "../src/pages/JobPage";
import { JobControls } from "../src/components/JobControls";
import type { JobDetail } from "../src/api/api";

vi.mock("@tanstack/react-query", () => ({ useQuery: () => ({ data: currentJob, dataUpdatedAt: 0 }) }));
vi.mock("../src/components/LogViewer", () => ({ LogViewer: () => null }));
let currentJob: JobDetail;
afterEach(cleanup);

const check = (over: Partial<JobDetail>) =>
  ({ id: "job", attempt_number: 3, name: "view-change", kind: "quint", state: "running", outcome: null, source: { project: "p", worktree: "w" }, host: "h", priority: 1, hold: null, pause_requested: false, elapsed_s: 0, queued_s_ago: 0, steps: [], series: [], cpus: 12, mem_gib: 80, peak_mem_gib: 0, last_output_s_ago: null, size: "big", workers: 4, checkpoint_workers: 4, ...over }) as unknown as JobDetail;

test("the_job_page_shows_the_engine_workers_against_the_cpus", () => {
  currentJob = check({});
  render(<JobPage id="job" />);
  expect(screen.getByText("workers 4 of 12 CPUs")).toBeTruthy();
  cleanup();
  currentJob = check({ kind: "container", workers: undefined, checkpoint_workers: undefined });
  render(<JobPage id="job" />);
  expect(screen.queryByText(/workers/)).toBeNull();
});

test("a_paused_tlc_check_resumes_with_its_checkpoint_workers_and_offers_no_size", () => {
  render(<JobControls job={check({ state: "paused", outcome: "paused" })} onChanged={() => {}} />);
  expect(screen.queryByLabelText("Size")).toBeNull();
  expect(screen.getByText("Continues with 4 workers: TLC recovers only with the threads that wrote its checkpoint")).toBeTruthy();
  cleanup();
  render(<JobControls job={check({ state: "paused", outcome: "paused", checkpoint_workers: null })} onChanged={() => {}} />);
  expect(screen.getByLabelText("Size")).toBeTruthy();
  expect(screen.getByText("One worker per CPU of the size")).toBeTruthy();
});
