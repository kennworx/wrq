// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { ResourceFigures } from "../src/components/ResourceFigures";

const figures = { cpu_mean: 1, cpu_median: 0.8, cpu_p90: 1.5, cpu_peak: 2, memory_peak: 1073741824, throttled_usec: 2500000, frozen_usec: 0 };
const data = { attempts: [{ attempt: 0, figures }, { attempt: 1, figures: null }], aggregate: { cpu_mean: 1, cpu_median: 0.8, cpu_p90: 1.5, cpu_peak: 2, memory_mean: 1048576, memory_median: 1048576, memory_p90: 2097152, memory_peak: 3145728 }, coverage: "partial" as const, missing_attempts: [1], partial_attempts: [0], last_n: { cpu_p90_median: 1.5, memory_peak_max: 1073741824 }, last_n_limit: 10 };
afterEach(cleanup);

test("shows attempt figures, raw aggregate coverage and recent summary", () => {
  render(<ResourceFigures figures={data} />);
  expect(screen.getByText("Attempt 1")).toBeTruthy();
  expect(screen.getByText("Attempt 2")).toBeTruthy();
  expect(screen.getByText(/2.5 s/)).toBeTruthy();
  expect(screen.getByText(/no contention data/)).toBeTruthy();
  expect(screen.getByText(/partial.*Attempt 1/i)).toBeTruthy();
  expect(screen.getByText(/missing.*Attempt 2/i)).toBeTruthy();
  expect(screen.getByText(/raw samples/i)).toBeTruthy();
  expect(screen.getByText(/last 10/i)).toBeTruthy();
  expect(screen.getByText(/same project and job name.*passed, failed or oom/i)).toBeTruthy();
});

test("CPU units use the singular only for exactly one core", () => {
  const { container } = render(<ResourceFigures figures={{ ...data, attempts: [{ attempt: 0, figures: { ...figures, cpu_mean: 1, cpu_median: 1.001, cpu_peak: 2, contended_share: 0.5 } }] }} />);
  expect(container.textContent).toContain("CPU mean 1 core · median 1 cores");
  expect(container.textContent).toContain("peak 2 cores");
  expect(container.textContent).toContain("pool contended 50% of the run");
});

test("small positive CPU readings do not appear as zero", () => {
  render(<ResourceFigures figures={{ ...data, attempts: [{ attempt: 0, figures: { ...figures, cpu_mean: 0.0001 } }], aggregate: { ...data.aggregate, cpu_mean: 0.0001 } }} />);
  expect(screen.getAllByText(/CPU mean <0.01 cores/)).toHaveLength(2);
});

test("shows unknown and unavailable without inventing zero figures", () => {
  const { rerender } = render(<ResourceFigures figures={{ ...data, attempts: [], aggregate: null, coverage: "unknown", missing_attempts: [], partial_attempts: [], last_n: null }} />);
  expect(screen.getByText(/coverage: unknown/i)).toBeTruthy();
  expect(screen.getByText(/no recent figures.*grouping key/i)).toBeTruthy();
  rerender(<ResourceFigures unavailable="metric store unavailable" />);
  expect(screen.getByText("metric store unavailable")).toBeTruthy();
});
