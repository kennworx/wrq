// @vitest-environment jsdom
import { readFileSync } from "node:fs";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { jobIcons } from "../src/components/jobIcons";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { JobCell } from "../src/components/JobCell";
import { JobPage } from "../src/pages/JobPage";
import { api, type Job, type JobDetail } from "../src/api/api";

const WORKTREE = "/home/dev/projects/wrq/w1343";
const LONG = "impl/341-a-resumed-tlc-or-quint-job-uses-the-workers-checkpoint";

const job = (source: Job["source"]): Job => ({
  id: "j", name: "check", kind: "container", state: "running", outcome: null, priority: 100, source, host: "host",
  cpus: 2, cpu_ids: [], mem_gib: 1, queued_s_ago: 0, elapsed_s: 0, position: null, lines: 0, live: true, note: null, hold: null, pause_requested: false,
});
afterEach(() => {
  vi.unstubAllGlobals();
  cleanup();
  vi.restoreAllMocks();
});

// r[verify ui.job-cell]
test("job identity is on the first line and icons alone on the second", () => {
  const base = { ...job({ project: "wrq", worktree: WORKTREE, branch: "feature/long-branch" }), name: "gate", priority: 200 };
  const { container, rerender } = render(<JobCell job={base} />);
  const lines = container.firstElementChild!.children;
  expect(lines[0]!.textContent).toBe("wrq / gate : feature/long-branch");
  expect(lines[1]!.textContent).toBe("200");
  expect(screen.getByTitle("feature/long-branch")).toBeTruthy();
  expect(screen.getByRole("button", { name: /branch/ })).toBeTruthy();
  const ci = { ...base, forgejo: { forge: "forgejo", project: "team/demo", commit: null, run: null, ref: "main", run_url: null } };
  rerender(<JobCell job={ci} />);
  expect(container.firstElementChild!.children[0]!.textContent).toBe("team/demo / gate : main");
});

// r[verify ui.icon-labels]
test("the_legend_lists_every_job_icon", () => {
  const legend = readFileSync("../mdbook/development/ui-requirements.md", "utf8");
  for (const [key, { label }] of Object.entries(jobIcons)) {
    expect(legend).toContain(`| \`${key}\` | ${label} |`);
  }
});

// r[verify ui.copy-job-id]
test("the two-line cell exposes and copies the full job id", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const base = { ...job({ project: "wrq", worktree: WORKTREE }), id: "long-full-job-id-123456" };
  const { container } = render(<JobCell job={base} />);
  expect(container.firstElementChild!.children).toHaveLength(2);
  expect(screen.getByText("check").getAttribute("title")).toBe(base.id);
  expect(container.textContent).not.toContain(base.id);
  expect(container.textContent).not.toContain(base.id.slice(0, 12));
  fireEvent.click(screen.getByRole("button", { name: "copy job id" }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(base.id));
  expect((await screen.findByRole("status")).textContent).toBe("Job id copied");
});

// r[verify ui.copy-job-id]
test("copy failure is reported without navigating the row", async () => {
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: vi.fn().mockRejectedValue(new Error("denied")) } });
  const navigate = vi.fn();
  render(<div onClick={navigate}><JobCell job={job({ project: "wrq", worktree: WORKTREE })} /></div>);
  const button = screen.getByRole("button", { name: "copy job id" });
  fireEvent.click(button);
  expect((await screen.findByRole("status")).textContent).toBe("Could not copy job id");
  expect(button.getAttribute("title")).toBe("Could not copy job id");
  expect(navigate).not.toHaveBeenCalled();
});

// r[verify ui.icon-labels]
test("badge icons have focusable labels and tooltips", () => {
  const base = job({ project: "wrq", worktree: WORKTREE });
  const { rerender } = render(<JobCell job={{ ...base, kind: "tla", size: "small", priority: 200 }} />);
  for (const label of ["tla", "small", "priority 200"]) {
    const badge = screen.getByRole("button", { name: label });
    fireEvent.focus(badge);
    expect(screen.getByRole("tooltip").textContent).toBe(label);
    fireEvent.blur(badge);
  }
  expect(screen.getByRole("button", { name: "priority 200" }).textContent).toBe("200");
  rerender(<JobCell job={{ ...base, kind: "quint", priority: 50 }} />);
  expect(screen.getByRole("button", { name: "size unknown" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "quint" })).toBeTruthy();
  rerender(<JobCell job={base} />);
  expect(screen.getByRole("button", { name: "container" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: /priority|size unknown|small/ })).toBeNull();
});

// r[verify ui.icon-labels]
test("each_job_kind_and_forgejo_has_a_named_icon", () => {
  const base = job({ project: "wrq", worktree: WORKTREE });
  const { rerender } = render(<JobCell job={base} />);
  expect(screen.getByRole("button", { name: "container" })).toBeTruthy();
  rerender(<JobCell job={{ ...base, kind: "tla" }} />);
  expect(screen.getByRole("button", { name: "tla" })).toBeTruthy();
  rerender(<JobCell job={{ ...base, kind: "quint" }} />);
  expect(screen.getByRole("button", { name: "quint" })).toBeTruthy();
  rerender(<JobCell job={{ ...base, forgejo: { forge: "forgejo", project: "repo", commit: null, run: null, ref: null, run_url: null } }} />);
  expect(screen.getByRole("button", { name: "Forge CI job" })).toBeTruthy();
  rerender(<JobCell hideKindAndBranch job={{ ...base, forgejo: { forge: "github", project: "repo", commit: null, run: null, ref: null, run_url: null } }} />);
  const ci = screen.getByRole("button", { name: "Forge CI job" });
  expect(ci.textContent).toBe("CI");
  fireEvent.focus(ci);
  expect(screen.getByRole("tooltip").textContent).toBe("Forge CI job");
  fireEvent.blur(ci);
  fireEvent.mouseEnter(ci);
  expect(screen.getByRole("tooltip").textContent).toBe("Forge CI job");
});

test("forgejo_source_is_shown_in_the_shared_cell_and_links_to_the_run", () => {
  const ci = { ...job({ project: "repo-2", worktree: "forgejo:repo-2" }), id: "ci-1234567890", name: "gate", forgejo: { forge: "forgejo", project: "team/demo", commit: "3a4b5c6d", run: 2739, ref: "main", run_url: "https://git.example/team/demo/actions/runs/2739" } };
  const { rerender } = render(<JobCell job={ci} />);
  expect(document.body.textContent).toContain("team/demo / gate : main");
  expect(screen.getByRole("link", { name: "team/demo" }).getAttribute("href")).toBe(ci.forgejo.run_url);
  expect(screen.getByRole("link", { name: "team/demo" }).getAttribute("title")).toContain("3a4b5c6d · run 2739");
  rerender(<JobCell job={{ ...ci, forgejo: { ...ci.forgejo, project: "repo-2", commit: null, run: null, ref: null, run_url: null } }} />);
  expect(document.body.textContent).toContain("repo-2 / gate");
});

test("a_long_forgejo_ref_is_cut_in_the_middle_and_whole_in_the_tooltip", () => {
  const ci = { ...job({ project: "repo-2", worktree: "forgejo:repo-2" }), forgejo: { forge: "forgejo", project: "team/demo", commit: null, run: null, ref: LONG, run_url: null } };
  render(<JobCell job={ci} />);
  const shown = screen.getByTitle(LONG);
  expect(shown.textContent).toBe(LONG);
  expect(shown.firstElementChild!.className).toContain("text-ellipsis");
});

test("the_cell_shows_the_branch_in_place_of_the_worker_directory", () => {
  render(<JobCell job={job({ project: "wrq", worktree: WORKTREE, branch: "impl/341-x" })} />);
  expect(screen.getByTitle("impl/341-x").textContent).toBe("impl/341-x");
  expect(document.body.textContent).not.toContain("w1343");
});

test("a_long_branch_is_cut_in_the_middle_and_whole_in_the_tooltip", () => {
  render(<JobCell job={job({ project: "wrq", worktree: WORKTREE, branch: LONG })} />);
  const shown = screen.getByTitle(LONG);
  expect(shown.textContent).toBe(LONG);
  expect(shown.firstElementChild!.className).toContain("text-ellipsis");
});

// r[verify ui.job-cell]
test("a_job_with_no_branch_keeps_the_directory_tail", () => {
  render(<JobCell job={job({ project: "wrq", worktree: WORKTREE })} />);
  expect(screen.getByTitle("wrq/w1343").textContent).toBe("wrq/w1343");
});

test.each([["pusher", "push"], [null, "schedule"], [undefined, undefined]])("the_job_page_links_the_forgejo_run and shows actor %s for %s", async (actor, event) => {
  const detail = { ...job({ project: "repo-2", worktree: "forgejo:repo-2" }), id: "ci-123", name: "gate", forgejo: { forge: "forgejo", project: "team/demo", commit: "3a4b5c6d", run: 2739, ref: "main", run_url: "https://git.example/runs/2739", actor, event }, attempt_number: 1, steps: [], series: [], peak_mem_gib: 0, last_output_s_ago: null } as unknown as JobDetail;
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("EventSource", class { addEventListener() {} close() {} });
  vi.spyOn(api, "job").mockResolvedValue(detail);
  vi.spyOn(api, "log").mockResolvedValue({ lines: [], total: 0 } as never);
  render(<QueryClientProvider client={new QueryClient()}><JobPage id="ci-123" /></QueryClientProvider>);
  const link = await screen.findByRole("link", { name: "team/demo" });
  expect(link.getAttribute("href")).toBe("https://git.example/runs/2739");
  expect(screen.getByRole("heading", { name: /gate · ci-123/ })).toBeTruthy();
  expect(screen.getByText("Forgejo actor").nextElementSibling?.textContent).toBe(actor ?? "(unverified)");
  expect(screen.getByText("Forgejo event").nextElementSibling?.textContent).toBe(event ?? "(unknown)");
});

test("the_job_page_header_shows_the_branch_and_keeps_the_worktree_in_the_tooltip", async () => {
  const detail = { ...job({ project: "wrq", worktree: WORKTREE, branch: "impl/341-x" }), attempt_number: 1, steps: [], series: [], peak_mem_gib: 0, last_output_s_ago: null } as unknown as JobDetail;
  vi.stubGlobal("ResizeObserver", class { observe() {} disconnect() {} });
  vi.stubGlobal("EventSource", class { addEventListener() {} close() {} });
  vi.spyOn(api, "job").mockResolvedValue(detail);
  vi.spyOn(api, "log").mockResolvedValue({ lines: [], total: 0 } as never);
  render(<QueryClientProvider client={new QueryClient()}><JobPage id="j" /></QueryClientProvider>);
  const shown = await screen.findByTitle("impl/341-x");
  expect(shown.textContent).toBe("impl/341-x");
  expect(document.body.textContent).not.toContain(WORKTREE);
});
