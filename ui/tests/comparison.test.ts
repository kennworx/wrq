import { expect, test } from "vite-plus/test";
import type { RunRecord } from "../src/api/api";
import { covers, line, outcomeWord, ownPoints, peak, reached, seriesPoints, stepped, value, versus } from "../src/lib/comparison";

const record = (over: Partial<RunRecord>): RunRecord => ({
  kind: "level", from_depth: 1, to_depth: 1, size: 100, counts_known: true, running_ms: 10_000, coarse: false,
  resources: { memory_current: 2 * 1024 ** 3, memory_peak: null, disk_bytes: 1024 ** 3 }, ...over,
});

test("a_stored_series_keeps_level_records_with_counters_and_converts_units", () => {
  const points = seriesPoints([
    record({}),
    record({ kind: "heartbeat", to_depth: 1 }),
    record({ from_depth: 2, to_depth: 2, running_ms: 25_000, counts_known: false }),
    record({ from_depth: 2, to_depth: 2, running_ms: 30_000, resources: { memory_current: null, memory_peak: 3 * 1024 ** 3, disk_bytes: 0 } }),
  ]);
  expect(points).toEqual([
    { from: 1, depth: 1, seconds: 10, size: 100, memory: 2, disk: 1, coarse: false },
    { from: 2, depth: 2, seconds: 30, size: 100, memory: 3, disk: 0, coarse: false },
  ]);
});

test("this_run_reads_the_level_rows_and_falls_back_for_an_older_coordinator", () => {
  const full = ownPoints([[10, 1, 5, 100, 20, 100, null, 0.5], [30, 2, 9, 250, 20, 150, 1.5, 0.75]], false);
  expect(full[1]).toEqual({ from: 2, depth: 2, seconds: 30, size: 150, memory: 1.5, disk: 0.75, coarse: false });
  expect(full[0]!.memory).toBeNull();
  const old = ownPoints([[10, 1, 5, 100, 20], [30, 2, 9, 250, 20]], true);
  expect(old[1]).toEqual({ from: 2, depth: 2, seconds: 30, size: 150, memory: null, disk: 0, coarse: true });
});

test("a_level_is_reached_by_the_first_record_that_covers_it_and_a_missing_one_has_no_point", () => {
  const points = seriesPoints([record({ from_depth: 1, to_depth: 4, running_ms: 60_000, coarse: true }), record({ from_depth: 5, to_depth: 6, running_ms: 120_000, coarse: true })]);
  expect(reached(points, 3)!.seconds).toBe(60);
  expect(reached(points, 5)!.seconds).toBe(120);
  expect(reached(points, 7)).toBeUndefined();
});

test("versus_gives_the_difference_and_the_ratio_of_this_run_over_theirs", () => {
  const own = ownPoints([[130, 40, 0, 0, 0, 1, 1, 1]], false)[0]!;
  const then = seriesPoints([record({ to_depth: 40, running_ms: 100_000 })])[0];
  expect(versus(own, then)).toEqual({ difference: 30, ratio: 1.3 });
  expect(versus(own, undefined)).toBeNull();
  expect(versus(own, { ...then!, seconds: 0 })).toBeNull();
  expect(versus({ ...own, seconds: 70 }, then)!.ratio).toBeCloseTo(0.7);
});

test("mixed_resolutions_draw_the_coarser_series_as_steps_and_the_finer_as_points", () => {
  const fine = seriesPoints([record({ to_depth: 1, running_ms: 10_000 }), record({ from_depth: 2, to_depth: 2, running_ms: 20_000 })]);
  const coarse = seriesPoints([record({ from_depth: 1, to_depth: 3, running_ms: 60_000, coarse: true }), record({ from_depth: 4, to_depth: 4, running_ms: 120_000, coarse: true })]);
  expect(stepped(fine)).toBe(false);
  expect(stepped(coarse)).toBe(true);
  expect(line(fine, "seconds", false)).toEqual([[1, 10], [2, 20]]);
  // A record of levels 1 to 3 is flat across them: no invented points between.
  expect(line(coarse, "seconds", true)).toEqual([[1, 60], [3, 60], [4, 120], [4, 120]]);
  // A series that never sampled memory draws nothing for it.
  expect(line(ownPoints([[10, 1, 0, 5, 0]], false), "memory", false)).toEqual([]);
});

test("a_record_of_several_levels_has_its_size_divided_over_them", () => {
  const [step] = seriesPoints([record({ from_depth: 1, to_depth: 4, size: 400, coarse: true })]);
  expect([covers(step!), value(step!, "size"), value(step!, "seconds")]).toEqual([4, 100, 10]);
  expect(line([step!], "size", true)).toEqual([[1, 100], [4, 100]]);
});

test("peaks_and_outcome_words", () => {
  const points = seriesPoints([record({ to_depth: 1 }), record({ from_depth: 2, to_depth: 2, resources: { memory_current: 5 * 1024 ** 3, memory_peak: null, disk_bytes: 0 } })]);
  expect(peak(points, "memory")).toBe(5);
  expect(peak(points, "disk")).toBe(1);
  expect(peak([], "memory")).toBeNull();
  expect(outcomeWord("Passed")).toBe("passed");
  expect(outcomeWord({ Failed: 1 })).toBe("failed");
});
