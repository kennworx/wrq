// @vitest-environment jsdom
import { afterEach, expect, test, vi } from "vite-plus/test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Updates } from "../src/pages/Updates";
import { historyVersionLabels, shortVersion } from "../src/lib/version";

const commit = "c".repeat(40);
const version = `0.1.0-${commit.slice(0, 7)}-20261130T005500Z`;
const current = `0.1.0-${"a".repeat(7)}-20261130T005320Z`;
const status = { current, running_ms: 30000, configured: true, check: `newer: ${commit}, gate green`, held: false, builds: [], history: [] };
const staged = (schema_changing: boolean) => ({ version, job_id: "build-1", state: "staged", detail: null, schema_changing });
const requests: object[] = [];

function page(overrides: object | (() => object) = {}, progress: object | (() => object) = staged(false)) {
  vi.stubGlobal("fetch", vi.fn(async (url: string, init?: RequestInit) => {
    if (init?.method === "POST") {
      const body = JSON.parse(String(init.body));
      requests.push(body);
      return Response.json({ version, message: body.verb === "apply" ? "apply scheduled" : "accepted" });
    }
    return Response.json(url.includes("/progress") ? (typeof progress === "function" ? progress() : progress) : { ...status, ...(typeof overrides === "function" ? overrides() : overrides) });
  }));
  return render(<QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}><Updates /></QueryClientProvider>);
}

afterEach(() => { cleanup(); vi.unstubAllGlobals(); requests.length = 0; });

test.each([
  [version, "0.1.0-ccccccc-20261130T005500Z"],
  [`0.1.0-${commit.slice(0, 7)}`, "0.1.0-ccccccc"],
  [`v${version}`, "0.1.0-ccccccc-20261130T005500Z"],
  ["0.1.0-1796397758", "0.1.0-1796397758"],
  [`nightly-${commit.slice(0, 7)}`, `nightly-${commit.slice(0, 7)}`],
  ["0.1.0-g123", "0.1.0-g123"],
])("formats %s as %s", (full, label) => expect(shortVersion(full)).toBe(label));

test("history preserves distinct second-level timestamps and ignores repeated references", () => {
  const collide = version.replace("005500Z", "005505Z");
  expect(historyVersionLabels([version, version]).get(version)).toBe("0.1.0-ccccccc-20261130T005500Z");
  expect([...historyVersionLabels([version, collide]).values()]).toEqual([
    "0.1.0-ccccccc-20261130T005500Z",
    "0.1.0-ccccccc-20261130T005505Z",
  ]);
});

test("history falls back to full names when short labels collide", () => {
  const collision = `v${version}`;
  const other = version.replace("005500Z", "005505Z");
  expect([...historyVersionLabels([version, collision, other]).values()]).toEqual([
    version,
    collision,
    "0.1.0-ccccccc-20261130T005505Z",
  ]);
});

test("shows the runner and gates the Update button on a green newer head", async () => {
  page({ check: `newer: ${commit}, gate red` });
  expect((await screen.findByTitle(current)).textContent).toBe("0.1.0-aaaaaaa-20261130T005320Z");
  expect(screen.getByText(commit)).toBeTruthy();
  expect(screen.getByText("Gate: red")).toBeTruthy();
  expect((screen.getByRole("button", { name: "Update" }) as HTMLButtonElement).disabled).toBe(true);
});

test("history distinguishes rebuilds while retaining full names in tooltips", async () => {
  const rebuild = version.replace("005500Z", "005505Z");
  page({ history: [{ version, applied_outcome: "applied" }, { version: rebuild, replaces: version, applied_outcome: "applied" }] });
  expect(await screen.findByText("0.1.0-ccccccc-20261130T005505Z")).toHaveProperty("title", rebuild);
  expect(screen.getAllByText("0.1.0-ccccccc-20261130T005500Z").map((node) => node.title)).toEqual([version, version]);
});

test("builds, then applies just the staged version once", async () => {
  page();
  fireEvent.click(await screen.findByRole("button", { name: "Update" }));
  await screen.findByText("apply scheduled");
  expect(requests).toEqual([{ verb: "build", expected_commit: commit }, { verb: "apply", version }]);
});

test("stops at the staged schema change and waits for explicit consent", async () => {
  page({}, staged(true));
  fireEvent.click(await screen.findByRole("button", { name: "Update" }));
  const confirm = await screen.findByRole("button", { name: "Confirm and apply" });
  expect(requests).toEqual([{ verb: "build", expected_commit: commit }]);
  fireEvent.click(confirm);
  await screen.findByText("apply scheduled");
  expect(requests[1]).toEqual({ verb: "apply", version, confirm_schema: true });
});

test("shows a failed check and unholds without asking to build", async () => {
  page({ check: "check failed: Forgejo unavailable", held: true });
  expect(await screen.findByText("Forgejo unavailable")).toBeTruthy();
  expect(screen.getByText("Autoupdate off")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Unhold" }));
  await screen.findByText("accepted");
  expect(requests).toEqual([{ verb: "unhold" }]);
});

test("can update the new checked head instead of confirming the earlier staged build", async () => {
  const newer = "d".repeat(40);
  let head = commit;
  page(() => ({ check: `newer: ${head}, gate green` }), staged(true));
  fireEvent.click(await screen.findByRole("button", { name: "Update" }));
  await screen.findByRole("button", { name: "Confirm and apply" });
  head = newer;
  fireEvent.click(screen.getByRole("button", { name: "Check now" }));
  expect(await screen.findByText(newer)).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Confirm and apply" })).toBeNull();
  const update = screen.getByRole<HTMLButtonElement>("button", { name: "Update" });
  await waitFor(() => expect(update.disabled).toBe(false));
  fireEvent.click(update);
  await waitFor(() => expect(requests).toEqual([{ verb: "build", expected_commit: commit }, { verb: "check" }, { verb: "build", expected_commit: newer }]));
});

const failure = { ...staged(false), state: "failed", detail: "linker failed", has_job: false };

test("shows the latest failed build even when older build A was applied more recently", async () => {
  page({ history: [{ version: current, applied_outcome: "applied", applied_ms: 40, build_finished_ms: 10 },
    { version, job_id: failure.job_id, applied_outcome: "never_applied", build_failure: failure.detail, build_finished_ms: 20 }], latest_failed_build: failure });
  const panel = await screen.findByRole("region", { name: "Build status" });
  expect(panel.textContent).toContain("linker failed");
  expect(screen.queryByRole("link", { name: "Build log" })).toBeNull();
});

test("links a retained failed Job, then clears the panel after a newer successful build", async () => {
  let failed = true;
  page(() => ({ latest_failed_build: failed ? { ...failure, has_job: true } : undefined }), failure);
  const log = await screen.findByRole("link", { name: "Build log" });
  expect(log.getAttribute("href")).toBe("/jobs/build-1#log-scroller");
  fireEvent.click(screen.getByRole("button", { name: "Update" }));
  await screen.findByText("accepted");
  failed = false;
  fireEvent.click(screen.getByRole("button", { name: "Check now" }));
  await waitFor(() => expect(screen.queryByRole("region", { name: "Build status" })).toBeNull());
});

test("shows fleet hosts, version mismatch, and graceful restart controls", async () => {
  page({
    hosts: [
      { host: "host", role: "coordinator", version: current, available: true },
      { host: "host1", role: "runner", version: current, available: true },
      { host: "host2", role: "runner", version, available: false },
    ],
  });
  const fleet = await screen.findByRole("region", { name: "Fleet" });
  expect(fleet.textContent).toContain("host1");
  expect(fleet.textContent).toContain("host2");
  expect(fleet.textContent).toContain("Mismatch");
  expect(fleet.textContent).toContain("Down");
  fireEvent.click(screen.getByRole("button", { name: "Restart" }));
  await screen.findByText("accepted");
  expect(requests).toEqual([{ verb: "restart" }]);
});

test("shows draining status and allows cancelling graceful restart", async () => {
  page({
    restart: { state: "draining", running_jobs: 2, reason: "graceful restart" },
  });
  expect(await screen.findByText(/Waiting for 2 running jobs to finish/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Cancel restart" }));
  await screen.findByText("accepted");
  expect(requests).toEqual([{ verb: "cancel-restart" }]);
});
