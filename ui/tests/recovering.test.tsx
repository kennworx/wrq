// @vitest-environment jsdom
import { afterEach, expect, test, vi } from "vite-plus/test";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { App } from "../src/App";
import { api } from "../src/api/api";

afterEach(() => {
  cleanup();
  window.history.pushState({}, "", "/");
  vi.restoreAllMocks();
});

const page = () =>
  render(
    <QueryClientProvider client={new QueryClient()}>
      <App />
    </QueryClientProvider>,
  );

test("says recovering, not an error, while the start checks the running jobs against Docker", async () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [] });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  vi.spyOn(api, "status").mockResolvedValue({ recovering: 3 });
  page();
  expect((await screen.findByRole("status")).textContent).toContain("Recovering: checking 3 running jobs against Docker");
  expect(screen.queryByText(/unreachable/)).toBeNull();
});

test("says nothing of recovery once the start is reconciled", async () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [] });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  const status = vi.spyOn(api, "status").mockResolvedValue({ recovering: null });
  page();
  await waitFor(() => expect(status).toHaveBeenCalled());
  expect(screen.queryByRole("status")).toBeNull();
});

test("shows what the runner uses of its own as the Hosts page's footer, and nothing where it cannot be read", async () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [] });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  const status = vi.spyOn(api, "status").mockResolvedValue({ recovering: null, usage: "runner uses 52.3 MiB and 1.2% CPU averaged over 3h 12m" });
  window.history.pushState({}, "", "/hosts");
  page();
  expect((await screen.findByText(/runner uses 52.3 MiB/)).textContent).toBe("runner uses 52.3 MiB and 1.2% CPU averaged over 3h 12m");
  cleanup();
  status.mockResolvedValue({ recovering: null, usage: null });
  page();
  await waitFor(() => expect(status).toHaveBeenCalledTimes(2));
  expect(screen.queryByText(/runner uses/)).toBeNull();
});

test("shows the version the runner runs, and nothing of one a runner does not report", async () => {
  vi.spyOn(api, "jobs").mockResolvedValue({ jobs: [] });
  vi.spyOn(api, "hosts").mockResolvedValue([]);
  const version = `0.1.0-${"a".repeat(7)}-20251118T210640Z`;
  const status = vi.spyOn(api, "status").mockResolvedValue({ recovering: null, version });
  page();
  expect((await screen.findByTitle(version)).textContent).toBe(" · 0.1.0-aaaaaaa-20251118T210640Z");
  cleanup();
  status.mockResolvedValue({ recovering: null });
  page();
  await waitFor(() => expect(status).toHaveBeenCalledTimes(2));
  expect(screen.queryByTitle(version)).toBeNull();
});
