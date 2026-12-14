// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { UsageProfile } from "../src/components/UsageProfile";

const profile = {
  steps: [{ elapsed_s: 0, cpu: 2, attempts: 3 }, { elapsed_s: 20, cpu: 1, attempts: 2 }],
  attempts_used: 3, coverage: "partial" as const, missing_attempts: [["old", 0] as [string, number]], partial_attempts: [], reason: null,
  position: { elapsed_s: 40, cpu_now: 1, expected_mean: 1, expected_max: 1.5 }, own_steps: null,
};
afterEach(cleanup);

test.each(["running", "ended"]) ("shows this run's mean CPU by ten-second step for a %s job", (state) => {
  render(<UsageProfile profile={{ ...profile, position: state === "running" ? profile.position : null, own_steps: [
    { elapsed_s: 0, cpu: 2, attempts: 1 }, { elapsed_s: 20, cpu: 3, attempts: 1 },
  ] }} declared={4} />);
  expect(screen.getByText(/Time since start.*This run/i)).toBeTruthy();
  const chart = screen.getByRole("img", { name: /CPU usage profile/i });
  expect(chart.querySelectorAll(".stroke-emerald-500")).toHaveLength(2);
  fireEvent.click(screen.getByText("Show profile data"));
  const own = screen.getByRole("table", { name: "This run CPU steps" });
  expect(within(within(own).getByText("0s–10s").closest("tr")!).getByText("2")).toBeTruthy();
  expect(within(own).getByText("10s–20s")).toBeTruthy();
  expect(within(own).getByText("No samples")).toBeTruthy();
});

test("coincident steps remain distinguishable in a narrow ten-minute chart", () => {
  const steps = Array.from({ length: 60 }, (_, i) => ({ elapsed_s: i * 10, cpu: 2, attempts: 1 }));
  render(<div style={{ width: 300 }}><UsageProfile profile={{ ...profile, steps, own_steps: steps }} declared={4} /></div>);
  const chart = screen.getByRole("img", { name: /CPU usage profile/i });
  const typical = chart.querySelector(".stroke-indigo-500")!;
  const own = chart.querySelector(".stroke-emerald-500")!;
  expect(own.getAttribute("y1")).toBe(typical.getAttribute("y1"));
  expect((Number(typical.getAttribute("x2")) - Number(typical.getAttribute("x1"))) * 300 / 400).toBeLessThan(6);
  expect(Number(typical.getAttribute("stroke-width"))).toBeGreaterThan(Number(own.getAttribute("stroke-width")));
  expect(own.getAttribute("stroke-dasharray")).toBeNull();
});

test("shows the profile, coverage, running position and live CPU", () => {
  render(<UsageProfile profile={{ ...profile, own_steps: [{ elapsed_s: 0, cpu: 2, attempts: 1 }] }} declared={4} liveCpu={1.25} />);
  const chart = screen.getByRole("img", { name: /CPU usage profile/i });
  expect(chart.querySelector(".stroke-emerald-500")).toBeTruthy();
  expect(chart.querySelector(".fill-sky-500")).toBeTruthy();
  expect(screen.getByText(/coverage: partial/i)).toBeTruthy();
  expect(screen.getByText(/old.*attempt 1/i)).toBeTruthy();
  expect(screen.getByText(/expected next 5 min: mean 1.*max 1.5 CPUs/i)).toBeTruthy();
  expect(screen.getByText(/live CPU 1.25 CPUs/i)).toBeTruthy();
  expect(screen.getByText(/At 40s:/)).toBeTruthy();
});

test("offers keyboard-accessible step values, coverage and missing intervals", () => {
  render(<UsageProfile profile={{ ...profile, own_steps: [{ elapsed_s: 10, cpu: 0.5, attempts: 1 }] }} declared={4} />);
  fireEvent.click(screen.getByText("Show profile data"));
  const typical = screen.getByRole("table", { name: "Typical CPU steps" });
  expect(within(typical).getByText("0s–10s")).toBeTruthy();
  expect(within(typical).getByText("10s–20s")).toBeTruthy();
  expect(within(typical).getByText("No samples")).toBeTruthy();
  expect(within(within(typical).getByText("0s–10s").closest("tr")!).getByText("3")).toBeTruthy();
  expect(within(within(typical).getByText("20s–30s").closest("tr")!).getByText("2")).toBeTruthy();
  const own = screen.getByRole("table", { name: "This run CPU steps" });
  expect(within(own).getByText("0.5")).toBeTruthy();
});

test("explains a missing profile and still shows an ended attempt series", () => {
  render(<UsageProfile profile={{ ...profile, steps: null, reason: "needs 3 earlier runs, has 1", position: null, own_steps: [{ elapsed_s: 0, cpu: 0.5, attempts: 1 }] }} declared={4} />);
  expect(screen.getByText("needs 3 earlier runs, has 1")).toBeTruthy();
  expect(screen.getByText(/Time since start.*This run/i)).toBeTruthy();
});

test("reports unavailable metrics and does not invent a live reading", () => {
  const { rerender } = render(<UsageProfile unavailable="metric store unavailable" declared={4} />);
  expect(screen.getByText("metric store unavailable")).toBeTruthy();
  rerender(<UsageProfile profile={profile} declared={4} />);
  expect(screen.getByText(/live CPU unavailable/i)).toBeTruthy();
});
