import type { Job } from "../api/api";
import { dur } from "../lib/format";
import { navigate } from "../lib/router";
import { Estimate, ProbeVerdict } from "./TlaPanel";
import { Badge, Muted } from "./primitives";

type Kind = NonNullable<Job["pause"]>["kind"];

/** Why a job is paused; null for a job that is not. A job from a coordinator that predates kinds reads as the owner's pause. */
export const pauseKind = (job: Pick<Job, "state" | "pause">): Kind | null => (job.state === "paused" ? (job.pause?.kind ?? "requested") : null);

/** A cap stop: the job needs more time than its size gives, so it waits for a decision. */
export const atCap = (job: Pick<Job, "state" | "pause">) => pauseKind(job) === "cap";

/** A pause that waits for the owner to act: the owner's own, or an interruption or failed resume. */
export const waitsForOwner = (job: Pick<Job, "state" | "pause">) => pauseKind(job) !== null && !atCap(job);

const WORDS: Record<Kind, string> = { requested: "paused", cap: "at its cap", interrupted: "interrupted", resume_failed: "resume failed" };

/** What a paused job reads as, saying why it is paused; null for a job that is not paused. */
export const pauseWord = (job: Pick<Job, "state" | "pause">) => {
  const kind = pauseKind(job);
  return kind ? WORDS[kind] : null;
};

const BIGGER: Record<string, string> = { small: "medium", medium: "big" };

/**
 * What a resume of a cap stop is pre-filled with: the next size up, unless the size cannot help (the biggest, or a TLC
 * checkpoint, which resumes only with its own CPU count), then twice the cap. `timeout` is in minutes, as the form takes it.
 */
export function resumeSuggestion(job: Pick<Job, "size" | "checkpoint_workers" | "pause">): { size?: string; timeout?: number } {
  const size = job.size && job.checkpoint_workers == null ? BIGGER[job.size] : undefined;
  if (size) return { size };
  const cap = job.pause?.tla?.cap_s;
  return cap ? { timeout: Math.ceil((2 * cap) / 60) } : {};
}

/** What the owner needs to decide on a cap stop: which cap, the time it ran, the size, the probe's verdict and the estimate. */
export function CapNote({ job }: { job: Job }) {
  const facts = job.pause?.tla;
  return (
    <div className="space-y-1">
      <Muted>{job.pause?.text}</Muted>
      {facts && (
        <>
          <Muted className="whitespace-nowrap tabular-nums">
            cap {dur(facts.cap_s)} · ran {dur(facts.running_s)} · size {job.size ?? "unknown"}
          </Muted>
          {facts.probe ? <ProbeVerdict probe={facts.probe} /> : <Muted>Probe unavailable.</Muted>}
          <div aria-label="estimate" className="text-xs">
            <span className="text-zinc-500 dark:text-zinc-400">Estimate </span>
            <Estimate tla={facts} />
          </div>
        </>
      )}
    </div>
  );
}

/** The top bar's count of the jobs that wait for a decision: only the cap stops, not a pause the owner chose. */
export function NeedsDecision({ jobs }: { jobs: Job[] | undefined }) {
  const n = (jobs ?? []).filter(atCap).length;
  if (n === 0) return null;
  return (
    <a
      href="/"
      title="Jobs that stopped at their size's time cap wait for a longer cap or size, a bounded model, or cancel"
      onClick={(e) => {
        e.preventDefault();
        navigate("/");
      }}
    >
      <Badge tone="bad" dot>
        <span className="max-sm:sr-only">{n} {n === 1 ? "needs" : "need"} a decision</span>
        <span aria-hidden="true" className="sm:hidden">{n}</span>
      </Badge>
    </a>
  );
}
