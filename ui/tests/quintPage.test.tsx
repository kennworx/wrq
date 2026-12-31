// @vitest-environment jsdom
// A Quint job is a TLA job: its page and its Running row show what a TLA job's show, from the same detail.
import { afterEach, beforeEach, expect, test, vi } from "vite-plus/test";
import { cleanup, render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { readdirSync, readFileSync } from "node:fs";
import { Front } from "../src/pages/Front";
import { TlaPanel } from "../src/components/TlaPanel";
import { api, type Job, type JobDetail } from "../src/api/api";

const KINDS = ["tla", "quint"] as const;
const id = (kind: Job["kind"]) => `run-${kind}-0123456789abcdef`;

const job = (kind: Job["kind"]): Job => ({
  id: id(kind), name: "model", kind, state: "running", outcome: null, priority: 50, source: { project: "wrq", worktree: "/w/one" }, host: "host", size: "small",
  cpus: 4, cpu_ids: [16, 17, 18, 19], mem_gib: 8, queued_s_ago: 0, elapsed_s: 300, position: null, lines: 0, live: true, note: null, hold: null, pause_requested: false,
});

const detail = (kind: Job["kind"], state: Job["state"] = "running", probe: unknown = null): JobDetail =>
  ({
    ...job(kind),
    state,
    tla: {
      running_s: 600,
      cap_s: 3600,
      levels: [[0, 1, 1, 0, 0], [60, 5, 2, 6_000_000, 10], [120, 9, 3, 12_400_000, 20]],
      progress: { depth: 9, generated: 30_000_000, distinct: 12_400_000, queue: 20, estimate: { state: "eta", eta_ms: 540_000, confidence: "firm" } },
      estimate_note: null,
      coarse: false,
      probe,
    },
  }) as unknown as JobDetail;

beforeEach(() => {
  vi.spyOn(api, "job").mockImplementation(async (wanted) => detail(KINDS.find((kind) => id(kind) === wanted) ?? "tla"));
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

/** The Running row of a job of `kind`, once its detail has arrived: the cells after the job's own. */
async function runningCells(kind: Job["kind"]) {
  const { container } = render(
    <QueryClientProvider client={new QueryClient()}>
      <Front jobs={[job(kind)]} hosts={[]} pending={false} onChanged={() => {}} />
    </QueryClientProvider>,
  );
  const row = container.querySelector(`[data-job="${id(kind)}"]`) as HTMLElement;
  await within(row).findByText("9m00s");
  const cells = [...row.querySelectorAll("td")].map((td) => td.textContent);
  cleanup();
  return cells.slice(1);
}

test("a_quint_job_shows_states_rate_and_eta_in_the_running_row_like_a_tla_job", async () => {
  const [tla, quint] = [await runningCells("tla"), await runningCells("quint")];
  expect(quint).toEqual(tla);
  expect(quint.join("|")).toContain("12.4M"); // states
  expect(quint.join("|")).toContain("6.2M"); // rate per minute
  expect(quint.join("|")).toContain("9m00s"); // eta
});

test("a_quint_job_page_panel_is_the_tla_panel_with_its_probe_at_a_pause", () => {
  const probe = { queue_percent: 45, growth_percent: 12, expanding: true };
  const html = (kind: Job["kind"], state: Job["state"], p: unknown) => {
    const { container } = render(<TlaPanel job={detail(kind, state, p)} />);
    const out = container.innerHTML;
    cleanup();
    return out;
  };
  for (const [state, p] of [["running", null], ["paused", probe], ["paused", null]] as const) expect(html("quint", state, p)).toBe(html("tla", state, p));
  render(<TlaPanel job={detail("quint", "paused", probe)} />);
  expect(screen.getByLabelText("probe").textContent).toContain("queue 45% of distinct states");
  expect(screen.getByLabelText("counters").textContent).toContain("12.4M");
  expect(screen.getByLabelText("estimate").textContent).toContain("9m00s");
});

test("no_page_code_branches_on_a_quint_job", () => {
  // Stats has separate routes by kind; the job page still treats both model kinds alike.
  const files = ["src", "src/api", "src/components", "src/lib", "src/pages"].flatMap((dir) =>
    readdirSync(dir)
      .filter((file) => (file.endsWith(".ts") || file.endsWith(".tsx")) && file !== "Stats.tsx")
      .map((file) => ({ file, path: `${dir}/${file}` })),
  );
  const named = files.flatMap(({ file, path }) =>
    readFileSync(path, "utf8")
      .split("\n")
      .map((line, n) => ({ at: `${file}:${n + 1}`, line }))
      .filter(({ line }) => /\bquint\b/.test(line)),
  );
  expect(named.map(({ at }) => at.split(":")[0]).sort()).toEqual(["JobCell.tsx", "api.ts", "api.ts", "jobIcons.tsx"]);
});
