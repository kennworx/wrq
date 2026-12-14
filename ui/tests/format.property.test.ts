/*
 * The text the page prints for counts, durations and memory sizes (`count`, `dur`, `gibText`, `writtenText` of
 * `src/format.ts`). Rules (the owner's decision of 2026-12-08): counts and durations read as the CLI prints them (`1.5k`,
 * `8m05s`, the fraction of a second dropped);
 * `writtenText` uses the largest unit the size fills, rounded down to a tenth, a fraction of a byte dropped; `gibText`
 * prints whole MiB while that rounds to less than 1024, then one decimal in the largest unit from GiB up, never 1024 of a
 * unit that has a larger one. Both drop a trailing '.0' and print '—' for what is not a finite number.
 *
 * The models count in whole tenths with BigInt, so no logarithm or float rounding is shared with production. The CLI is
 * ported, not run: `count` of `tla_progress.rs` (`client.rs` has its own `span`).
 *
 * Limits: no negative inputs; `gibText` gets whole numbers of bytes; above 2^50 bytes a size within one part in 2^50 of a
 * rounding edge may print either side of it, as production divides doubles.
 */
import fc from "fast-check";
import { expect, test } from "vite-plus/test";
import { count, dur, gibText, writtenText } from "../src/lib/format";

const check = <T>(arbitrary: fc.Arbitrary<T>, examples: T[], holds: (value: T) => void, numRuns = 100) =>
  fc.assert(fc.property(arbitrary, holds), { seed: 1, numRuns, examples: examples.map((x): [T] => [x]) });

test("count prints as the CLI does", () => {
  const whole = fc.oneof(fc.integer({ min: 0, max: 5000 }), fc.integer({ min: 0, max: 2_000_000 }), fc.integer({ min: 0, max: 2_000_000_000_000 }));
  check(whole, [999, 1000, 1_000_000, 1_000_000_000], (n) => {
    const [unit, suffix] = n < 1e6 ? [1000n, "k"] : n < 1e9 ? [1_000_000n, "M"] : [1_000_000_000n, "B"];
    const big = BigInt(n);
    expect(count(n)).toBe(n < 1000 ? `${n}` : `${big / unit}.${((big % unit) * 10n) / unit}${suffix}`);
  });
});

/** The CLI's `span` of a whole number of seconds. */
const spanned = (s: number): string => {
  const two = (n: number) => `${n}`.padStart(2, "0");
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.trunc(s / 60)}m${two(s % 60)}s`;
  return `${Math.trunc(s / 3600)}h${two(Math.trunc((s % 3600) / 60))}m`;
};

test("dur drops the fraction and prints as the CLI does", () => {
  const whole = fc.oneof(fc.integer({ min: 0, max: 59 }), fc.integer({ min: 60, max: 3599 }), fc.integer({ min: 3600, max: 400_000 }));
  const seconds = fc.tuple(whole, fc.oneof(fc.constant(0), fc.integer({ min: 1, max: 999 })));
  check<[number, number]>(seconds, [[59, 0], [60, 0], [485, 0], [3600, 0], [7830, 0], [8, 700], [312, 345]], ([w, ms]) => {
    expect(dur(w + ms / 1000)).toBe(spanned(w));
  });
});

// A size is `thousandths` of the unit 1024^`unit`, or `below` bytes short of the next unit (where the unit and the rounding
// are decided), or no number at all.
type Size = { unit: number; thousandths: number } | { unit: number; below: number } | "NaN" | "Infinity" | "-Infinity" | "absent";

const unit = fc.integer({ min: 0, max: 8 });
const sizes: fc.Arbitrary<Size> = fc.oneof(
  { weight: 5, arbitrary: fc.record({ unit, thousandths: fc.oneof(fc.integer({ min: 0, max: 20_000 }), fc.integer({ min: 0, max: 1_024_000 }), fc.integer({ min: 1_023_000, max: 1_024_000 })) }) },
  { weight: 3, arbitrary: fc.record({ unit, below: fc.integer({ min: 0, max: 2000 }) }) },
  { weight: 1, arbitrary: fc.constantFrom("NaN" as const, "Infinity" as const, "-Infinity" as const, "absent" as const) },
);
const SIZES: Size[] = [
  "NaN",
  "Infinity",
  "absent",
  { unit: 2, thousandths: 0 },
  { unit: 2, thousandths: 400 },
  { unit: 2, thousandths: 1_023_500 }, // rounds to 1024 MiB
  { unit: 3, thousandths: 1000 },
  { unit: 3, below: 1 }, // a byte under 1 TiB
  { unit: 4, below: 1 }, // a byte under 1 PiB
];

/** The size in bytes. Whole, except that a size under one KiB may keep a fraction. */
const bytesOf = (size: Size): number | undefined => {
  if (size === "absent") return undefined;
  if (typeof size === "string") return Number(size);
  if ("below" in size) return Math.max(0, 1024 ** (size.unit + 1) - size.below);
  const bytes = (size.thousandths / 1000) * 1024 ** size.unit;
  return bytes < 1024 ? bytes : Math.floor(bytes);
};

const UNITS = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB", "ZiB", "YiB"] as const;
/** The largest unit, from `least` up, that `bytes` fills. */
const filled = (bytes: bigint, least: number) => UNITS.reduce((best, _, e) => (e > best && bytes >= 1024n ** BigInt(e) ? e : best), least);
const tenthsText = (tenths: bigint, e: number) => `${tenths / 10n}${tenths % 10n ? `.${tenths % 10n}` : ""} ${UNITS[e]}`;

/** The texts a size may print: one, below 2^50 bytes. */
const allowed = (size: Size, print: (bytes: bigint) => string): string[] => {
  const raw = bytesOf(size);
  if (raw === undefined || !Number.isFinite(raw)) return ["—"];
  const bytes = BigInt(Math.floor(raw));
  const slack = bytes >> 50n;
  return [print(bytes), print(bytes - slack), print(bytes + slack)];
};

const written = (bytes: bigint): string => {
  const e = filled(bytes, 0);
  return tenthsText((bytes * 10n) / 1024n ** BigInt(e), e);
};

/** Half up, in whole tenths of the unit 1024^`e`. */
const nearestTenths = (bytes: bigint, e: number) => (bytes * 20n + 1024n ** BigInt(e)) / (2n * 1024n ** BigInt(e));

const memory = (bytes: bigint): string => {
  const mib = (bytes * 2n + 1024n ** 2n) / (2n * 1024n ** 2n);
  if (mib < 1024n) return `${mib} MiB`;
  const held = bytes > 1024n ** 3n ? bytes : 1024n ** 3n;
  const e = filled(held, 3);
  const tenths = nearestTenths(held, e);
  return tenths >= 10_240n && e < 8 ? tenthsText(nearestTenths(held, e + 1), e + 1) : tenthsText(tenths, e);
};

test("writtenText rounds down in the largest unit filled", () => {
  check(sizes, SIZES, (size) => void expect(allowed(size, written)).toContain(writtenText(bytesOf(size))), 300);
});

test("gibText never prints 1024 of a unit that has a larger one", () => {
  const gib = (bytes: number | undefined) => (bytes === undefined ? Number.NaN : Math.floor(bytes) / 1024 ** 3);
  check(sizes, SIZES, (size) => void expect(allowed(size, memory)).toContain(gibText(gib(bytesOf(size)))), 300);
});
