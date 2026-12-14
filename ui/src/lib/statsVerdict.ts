import type { StatsNumbers } from "../api/api";
import { gibText } from "./format";
import type { Tone } from "../components/primitives";

/** A verdict in words and the tone it reads in. */
export type Verdict = { text: string; tone: Tone };

/** How much headroom a suggested declaration keeps over the largest peak. */
const HEADROOM = 2;

/** The rules the verdicts follow, in order; the Stats page prints them under its title. */
export const VERDICT_RULES =
  "Verdicts, first rule that fits: a run that reached its memory limit (out of memory) needs the next size; " +
  "every run stopped at the time cap (the At cap column; a pause the owner chose is not one) needs a longer cap or a bounded model; " +
  "a declaration that is more than twice the largest peak could be lowered to twice the largest peak, rounded up to a whole GiB; " +
  "anything else is sized about right. Waste is the memory held and never used: declared minus the largest peak, for the median running hour.";

/** What the numbers of one job name say about how it is sized. */
export function verdict(row: Pick<StatsNumbers, "runs" | "outcomes" | "cap_s" | "ratio"> & { kind: string; declared_gib: number | null; peak_max_gib: number | null }): Verdict {
  const { runs, outcomes } = row;
  const oom = outcomes.oom ?? 0;
  const runsText = `${runs} run${runs === 1 ? "" : "s"}`;
  if (oom > 0) {
    const fix = row.kind === "container" ? "a larger memory declaration" : "the next size";
    return { text: `reaches its memory limit in ${oom} of ${runsText}: needs ${fix}`, tone: "bad" };
  }
  if (row.cap_s != null && (outcomes.at_cap ?? 0) === runs) {
    return { text: "stops at its time cap in every run: needs a longer cap or a bounded model", tone: "warn" };
  }
  if (row.ratio == null || row.declared_gib == null || row.peak_max_gib == null) return { text: "no memory reading: cannot judge the declaration", tone: "neutral" };
  const could = Math.max(1, Math.ceil(row.peak_max_gib * HEADROOM));
  if (could < row.declared_gib) {
    return { text: `declared ${gibText(row.declared_gib)}, peak never above ${gibText(row.peak_max_gib)}: could declare ${gibText(could)}`, tone: "info" };
  }
  return { text: `sized about right: peak ${gibText(row.peak_max_gib)} of ${gibText(row.declared_gib)}`, tone: "good" };
}
