/*
 * The log viewer's line cache (`src/logCache.ts`). The log only grows; windows of 200 lines arrive from fetches in any order,
 * the live tail appends from any line, and trimming drops windows. Rules (the owner's decision of 2026-12-08), for every
 * order of those steps and of clearing:
 *   - a returned line is the log's line at that number;
 *   - a window is called complete exactly when every line the log has of it is held;
 *   - after trimming, the cache holds no more than `max` windows (40 by default), except windows in `keep`;
 *   - a delivered line can be read until its window is evicted (least recently used first, never a kept one, only beyond
 *     `max`), or a gap or a clear drops it. A fetched copy is stored unless the one held is longer.
 * A delivery by fetch, a touch and the tail opening a window use it.
 *
 * The model keeps the delivery each line number came from and when each window was last used.
 *
 * Limits: a log that is replaced (the tail's reset) is not generated; the viewer clears the cache then. Whether appending to
 * a held window marks it recently used is not promised, so the model accepts either, the same way throughout a run.
 */
import fc from "fast-check";
import { expect, test } from "vite-plus/test";
import { WindowCache } from "../src/lib/logCache";

type Step =
  | { op: "grow"; by: number }
  | { op: "fetch"; w: number }
  | { op: "deliver"; which: number }
  | { op: "tail"; from: number; count: number }
  | { op: "trim"; keep: number[] }
  | { op: "touch"; w: number }
  | { op: "far"; count: number }
  | { op: "clear" };
type Run = { max: number | undefined; length: number; steps: Step[] };

const WIN = 200;
const SPAN = 7; // windows 0 to 6 are read after each step
// Windows from here on are past the end of every log, so their fetched copy is empty. They let a run hold more windows
// than the default size.
const FAR = 100;

// `keep` is a set, as the viewer keeps every window in view; tails often start on a window's first line, so that they open
// windows and run on from them.
const w = fc.integer({ min: 0, max: 4 });
const step: fc.Arbitrary<Step> = fc.oneof(
  { weight: 3, arbitrary: fc.record({ op: fc.constant("fetch" as const), w: fc.constant(0) }) },
  { weight: 3, arbitrary: fc.record({ op: fc.constant("deliver" as const), which: fc.nat(3) }) },
  { weight: 3, arbitrary: fc.record({ op: fc.constant("tail" as const), from: fc.integer({ min: 0, max: 40 }), count: fc.integer({ min: 1, max: 40 }) }) },
  fc.record({ op: fc.constant("grow" as const), by: fc.integer({ min: 1, max: 300 }) }),
  fc.record({ op: fc.constant("fetch" as const), w }),
  fc.record({ op: fc.constant("deliver" as const), which: fc.nat(3) }),
  fc.record({ op: fc.constant("tail" as const), from: fc.oneof(fc.constantFrom(0, 200, 400), fc.integer({ min: 0, max: 40 }), fc.integer({ min: 0, max: 900 })), count: fc.oneof(fc.integer({ min: 1, max: 40 }), fc.integer({ min: 1, max: 300 })) }),
  fc.record({ op: fc.constant("trim" as const), keep: fc.uniqueArray(w, { maxLength: 5 }) }),
  fc.record({ op: fc.constant("touch" as const), w }),
  fc.record({ op: fc.constant("far" as const), count: fc.integer({ min: 1, max: 45 }) }),
  fc.record({ op: fc.constant("clear" as const) }),
);
const runs: fc.Arbitrary<Run> = fc.record({ max: fc.option(fc.integer({ min: 0, max: 3 }), { nil: undefined }), length: fc.integer({ min: 0, max: 700 }), steps: fc.array(step, { maxLength: 14, size: "max" }) });

const get = (n: number): Step[] => [{ op: "fetch", w: n }, { op: "deliver", which: 0 }];
const tail = (from: number, count: number): Step => ({ op: "tail", from, count });
const trim = (...keep: number[]): Step => ({ op: "trim", keep });
const run = (max: number | undefined, length: number, ...steps: Step[]): [Run] => [{ max, length, steps }];

const EXAMPLES = [
  run(3, 10, { op: "fetch", w: 0 }, { op: "grow", by: 20 }, tail(0, 30), { op: "deliver", which: 0 }), // late short fetch
  run(3, 100, tail(0, 5), tail(50, 5)), // tail past a gap
  run(1, 600, tail(0, 300), tail(400, 10), trim(4)), // three windows, room for one
  run(1, 400, tail(0, 300), tail(200, 200), { op: "touch", w: 0 }, trim(4)), // a touched window outlives a newer one
  run(1, 400, tail(0, 300), tail(200, 200), trim(0)), // the oldest window is on screen
  run(1, 400, ...get(0), ...get(1), ...get(0), trim()), // a window fetched again is newest
  run(1, 700, tail(0, 300), tail(400, 300), tail(200, 200), trim(0, 1, 2)), // more windows on screen than room
  run(undefined, 400, tail(0, 10), { op: "far", count: 39 }, trim(), { op: "far", count: 40 }, trim()), // the default size
  run(1, 400, tail(0, 5), ...get(1), tail(5, 5), trim()), // append to an older window: the open choice
];

const lines = (from: number, to: number, service: string) => Array.from({ length: Math.max(0, to - from) }, (_, k) => ({ text: `line ${from + k}`, stream: "stdout", service }));

/** The real cache, read after every step. A cell is "text#delivery", or "" for no line. */
function drive(h: Run) {
  const cache = h.max === undefined ? new WindowCache() : new WindowCache(h.max);
  let length = h.length;
  let tag = 0;
  const inflight: [number, ReturnType<typeof lines>][] = [];
  return h.steps.map((s) => {
    if (s.op === "grow") length += s.by;
    if (s.op === "fetch") inflight.push([s.w, lines(s.w * WIN, Math.min(length, (s.w + 1) * WIN), `fetch ${tag++}`)]);
    if (s.op === "deliver" && inflight.length) cache.put(...inflight.splice(s.which % inflight.length, 1)[0]!);
    if (s.op === "tail") cache.append(s.from, lines(s.from, Math.min(length, s.from + s.count), `tail ${tag++}`));
    if (s.op === "touch") cache.touch(s.w);
    if (s.op === "far") for (let k = 0; k < s.count; k++) cache.put(FAR + k, []);
    if (s.op === "trim") cache.trim(new Set(s.keep));
    if (s.op === "clear") cache.clear();
    const cells = Array.from({ length: SPAN }, (_, n) => {
      const held = Array.from({ length: WIN }, (_, off) => {
        const line = cache.get(n * WIN + off);
        return line ? `${line.text}#${line.service}` : "";
      });
      while (held.at(-1) === "") held.pop();
      return held;
    });
    return { cells, complete: Array.from({ length: SPAN }, (_, n) => cache.complete(n, length)), size: cache.size, length };
  });
}

/** A delivery per line number and a last-use time per window held. Eviction takes the stalest windows not kept. */
function model(h: Run, appendUses: boolean) {
  const max = h.max ?? 40;
  const used = new Map<number, number>();
  const from = new Map<number, string>();
  let clock = 0;
  let length = h.length;
  let tag = 0;
  const inflight: [number, number, string][] = [];
  const use = (n: number) => used.set(n, ++clock);
  const heldOf = (n: number) => Array.from({ length: WIN }, (_, off) => from.get(n * WIN + off)).filter((t) => t !== undefined);
  const drop = (n: number) => {
    used.delete(n);
    for (let off = 0; off < WIN; off++) from.delete(n * WIN + off);
  };
  return h.steps.map((s) => {
    let limit = Infinity;
    if (s.op === "grow") length += s.by;
    if (s.op === "fetch") inflight.push([s.w, Math.max(0, Math.min(WIN, length - s.w * WIN)), `fetch ${tag++}`]);
    if (s.op === "deliver" && inflight.length) {
      const [n, count, delivery] = inflight.splice(s.which % inflight.length, 1)[0]!;
      if (heldOf(n).length <= count) {
        drop(n);
        for (let off = 0; off < count; off++) from.set(n * WIN + off, delivery);
      }
      use(n);
    }
    if (s.op === "tail") {
      const delivery = `tail ${tag++}`;
      for (let i = s.from; i < Math.min(length, s.from + s.count); i++) {
        const n = Math.floor(i / WIN);
        if (i % WIN !== 0 && !from.has(i - 1)) {
          drop(n);
          continue;
        }
        if (appendUses || !used.has(n)) use(n);
        from.set(i, delivery);
      }
    }
    if (s.op === "touch" && used.has(s.w)) use(s.w);
    if (s.op === "far") for (let k = 0; k < s.count; k++) use(FAR + k);
    if (s.op === "trim") {
      limit = Math.max(max, s.keep.filter((n) => used.has(n)).length);
      const stalest = [...used].filter(([n]) => !s.keep.includes(n)).sort((a, b) => a[1] - b[1]);
      for (const [n] of stalest.slice(0, Math.max(0, used.size - max))) drop(n);
    }
    if (s.op === "clear") for (const n of [...used.keys()]) drop(n);
    const cells = Array.from({ length: SPAN }, (_, n) => heldOf(n).map((t, off) => `line ${n * WIN + off}#${t}`));
    return { cells, size: used.size, limit };
  });
}

function check(h: Run) {
  const seen = drive(h);
  const expected = [model(h, false), model(h, true)];
  for (const [at, { cells, complete, size, length }] of seen.entries()) {
    const after = `after step ${at + 1}`;
    for (const [n, said] of complete.entries()) {
      const has = Math.max(0, Math.min(WIN, length - n * WIN));
      expect(said, `window ${n} complete ${after}`).toBe(Array.from({ length: has }, (_, off) => cells[n]![off]).every(Boolean));
    }
    expect(size, `windows ${after}`).toBeLessThanOrEqual(Math.max(...expected.map((shots) => shots[at]!.limit)));
  }
  // Production follows one answer to the open choice for the whole run. Each of the model's cells carries its own line
  // number, so this also holds every returned line to the log.
  const state = (shots: { cells: string[][]; size: number }[]) => JSON.stringify(shots.map(({ cells, size }) => [cells, size]));
  expect(expected.map(state)).toContain(state(seen));
}

test("the log cache holds the right lines and evicts the least recently used windows", () => {
  fc.assert(fc.property(runs, check), { seed: 1, numRuns: 300, examples: EXAMPLES });
});
