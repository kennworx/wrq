// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { JobPage } from "../src/pages/JobPage";
import { BuildLog } from "../src/components/BuildLog";
import { Queue } from "../src/components/Queue";
import type { JobDetail } from "../src/api/api";

vi.mock("../src/components/LogViewer", () => ({ LogViewer: () => <h2>Job log</h2> }));
const reason = "building image (12 m 40 s, no output for 11 m)";
const job = { id: "job", name: "test", kind: "container", state: "queued", source: { project: "wrq", worktree: "/work" }, host: "host", priority: 1, position: 1, attempt_number: 0, steps: [], series: [], cpus: 1, mem_gib: 1, peak_mem_gib: 0, elapsed_s: 0, queued_s_ago: 760, build_waiting: reason, has_build_log: true } as unknown as JobDetail;

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

test("the queue shows the image build reason rather than an admission estimate", () => {
  render(<Queue jobs={[job]} hosts={undefined} pending={false} />);
  expect(screen.getByText("building image: 12m40s").title).toBe(reason);
});

test.each([false, true])("job page shows its retained build log above the job log (failed: %s)", async (failed) => {
  const detail = failed ? { ...job, state: "ended", outcome: "error", build_waiting: null, note: "image build failed: exit 1" } : job;
  vi.stubGlobal("fetch", vi.fn(async (path: string) => new Response(JSON.stringify(path.includes("/build-log")
    ? { from: 0, total: 1, lines: [failed ? "compiler failed" : "installing dependencies"] } : detail))));
  const query = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  render(<QueryClientProvider client={query}><JobPage id="job" /></QueryClientProvider>);
  const section = await screen.findByRole("region", { name: "Image build log" });
  await within(section).findByText(failed ? "build: compiler failed" : "build: installing dependencies");
  expect(section.compareDocumentPosition(screen.getByRole("heading", { name: "Job log" })) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  if (failed) expect(screen.getByRole("link", { name: "image build failed: exit 1" }).getAttribute("href")).toBe("#build-log");
  else expect(screen.getByText(reason)).toBeTruthy();
});

test.each([undefined, "guest"])("job page shows only a recorded owner (%s)", async (owner) => {
  vi.stubGlobal("fetch", vi.fn(async () => new Response(JSON.stringify({ ...job, has_build_log: false, source: { ...job.source, owner } }))));
  const query = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  render(<QueryClientProvider client={query}><JobPage id="job" /></QueryClientProvider>);
  await screen.findByRole("heading", { name: "Job log" });
  if (owner) {
    expect(screen.getByText("Owner (unverified)")).toBeTruthy();
    expect(screen.getByText(owner)).toBeTruthy();
  } else {
    expect(screen.queryByText("Owner (unverified)")).toBeNull();
  }
});

test("live updates do not snap a reader back to the bottom", async () => {
  const fetch = vi.fn(async () => new Response(JSON.stringify({ from: 0, total: 1, lines: ["first"] })));
  vi.stubGlobal("fetch", fetch);
  const query = new QueryClient();
  const { container } = render(<QueryClientProvider client={query}><BuildLog id="job" live /></QueryClientProvider>);
  await screen.findByText("build: first");
  const pane = container.querySelector("pre")!;
  Object.defineProperty(pane, "scrollHeight", { value: 400 });
  pane.scrollTop = 20;
  fireEvent.scroll(pane);
  await waitFor(() => expect(query.getQueryData(["build-log", "job", 0, true])).toBeDefined());
  fetch.mockImplementation(async () => new Response(JSON.stringify({ from: 0, total: 2, lines: ["first", "new"] })));
  await query.invalidateQueries({ queryKey: ["build-log"] });
  await screen.findByText("build: new");
  expect(pane.scrollTop).toBe(20);
  fireEvent.click(screen.getByRole("button", { name: "Follow" }));
  expect(pane.scrollTop).toBe(400);
});
