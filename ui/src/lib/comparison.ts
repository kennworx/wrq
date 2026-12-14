import type { RunRecord, TlaDetail } from "../api/api";

/** One level (or, for a record covering several, a step of levels) of a run: when it was reached and what it held. */
export type Point = {
  /** The first and the last level the record covers: a record of several levels is a step, never several points. */
  from: number;
  depth: number;
  seconds: number;
  /** New distinct states of the level, or of all the levels the record covers. */
  size: number;
  /** GiB; null before the first memory sample. */
  memory: number | null;
  disk: number;
  coarse: boolean;
};

export type Metric = "seconds" | "size" | "memory" | "disk";

const GIB = 1024 ** 3;

/** This run's points, from the job page's level rows; an older coordinator sends no size, memory or disk. */
export function ownPoints(levels: TlaDetail["levels"], coarse: boolean): Point[] {
  return levels.map((row, i) => ({
    from: i > 0 ? levels[i - 1]![1] + 1 : row[1],
    depth: row[1],
    seconds: row[0],
    size: row[5] ?? row[3] - (levels[i - 1]?.[3] ?? 0),
    memory: row[6] ?? null,
    disk: row[7] ?? 0,
    coarse,
  }));
}

/** An earlier run's points, from its stored series: the level records that know their counters. */
export function seriesPoints(series: RunRecord[]): Point[] {
  return series
    .filter((record) => record.kind === "level" && record.counts_known)
    .map((record) => {
      const memory = record.resources.memory_current ?? record.resources.memory_peak;
      return {
        from: record.from_depth,
        depth: record.to_depth,
        seconds: record.running_ms / 1000,
        size: record.size,
        memory: memory == null ? null : memory / GIB,
        disk: record.resources.disk_bytes / GIB,
        coarse: record.coarse,
      };
    });
}

/** The point that first reaches `depth`: a record covering it reached it at its own time. */
export const reached = (points: Point[], depth: number): Point | undefined => points.find((point) => point.depth >= depth);

/** A series is drawn as steps when any of its records is coarse or covers more than one level. */
export const stepped = (points: Point[]): boolean => points.some((point) => point.coarse || point.from < point.depth);

/** The levels a point covers: one, or the several a coarse record covers. */
export const covers = (point: Point): number => Math.max(1, point.depth - point.from + 1);

/** A point's value of `metric`; a record of several levels has its new states divided over them, the average per level. */
export const value = (point: Point, metric: Metric): number | null => (metric === "size" ? point.size / covers(point) : point[metric]);

/**
 * This run at `depth` against an earlier run's point there: the elapsed difference in seconds and the ratio
 * (this run's time over theirs, so 1.3 is 1.3 times slower). Null when theirs never reached the level or took no time.
 */
export function versus(own: Point, then: Point | undefined): { difference: number; ratio: number } | null {
  if (!then || then.seconds <= 0) return null;
  return { difference: own.seconds - then.seconds, ratio: own.seconds / then.seconds };
}

/** The run's largest value of `metric`, or null with none known. */
export function peak(points: Point[], metric: Metric): number | null {
  const values = points.map((point) => value(point, metric)).filter((v): v is number => v != null);
  return values.length ? Math.max(...values) : null;
}

/**
 * The points of a polyline for `metric`: one per level, or for a stepped series a flat run across the levels each
 * record covers. Rows are `[depth, value]`; points without a value are left out.
 */
export function line(points: Point[], metric: Metric, asSteps: boolean): [number, number][] {
  const out: [number, number][] = [];
  for (const point of points) {
    const v = value(point, metric);
    if (v == null) continue;
    if (asSteps) out.push([point.from, v]);
    out.push([point.depth, v]);
  }
  return out;
}

/** What an outcome of the run history reads as: `Passed` and `{ Failed: 1 }` are `passed` and `failed`. */
export function outcomeWord(outcome: string | Record<string, unknown>): string {
  const word = typeof outcome === "string" ? outcome : (Object.keys(outcome)[0] ?? "unknown");
  return word.toLowerCase();
}
