import { useQueryClient } from "@tanstack/react-query";
import { Pause, Play } from "lucide-react";
import { useState, type FormEvent } from "react";
import { api, type Drain, type Job, type QueueHold } from "../api/api";
import { clock, dur } from "../lib/format";
import { Button, inputClass } from "./primitives";

/** Run one call on the queue, then re-read the hold; a refusal is shown in the server's words. */
function useQueueCall() {
  const client = useQueryClient();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function run(call: () => Promise<void>, done?: () => void) {
    setBusy(true);
    setError(null);
    try {
      await call();
      done?.();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
      await client.invalidateQueries({ queryKey: ["status"] });
      await client.invalidateQueries({ queryKey: ["jobs"] });
    }
  }
  return { busy, error, run };
}

const Failure = ({ error }: { error: string | null }) =>
  error && (
    <div role="alert" className="rounded-md border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-700 dark:border-red-500/30 dark:bg-red-500/10 dark:text-red-300">
      {error}
    </div>
  );

/**
 * The bar's button for the whole queue: an icon with a text tooltip. A free queue asks first (what the hold does, and an
 * optional reason for the banner); a held one is released at once, as undoing a hold needs no second thought.
 */
export function QueueHoldButton({ hold }: { hold: QueueHold | null | undefined }) {
  const { busy, error, run } = useQueueCall();
  const [asking, setAsking] = useState(false);
  const [reason, setReason] = useState("");
  const label = hold ? "Release the queue" : "Hold the queue";
  const Icon = hold ? Play : Pause;
  const confirm = (e: FormEvent) => {
    e.preventDefault();
    void run(() => api.holdQueue(reason.trim()), () => setAsking(false));
  };
  return (
    <div className="relative order-2 shrink-0 sm:order-none">
      <Button className="max-sm:size-9" icon aria-label={label} title={label} active={Boolean(hold)} disabled={busy} onClick={() => (hold ? void run(api.releaseQueue) : setAsking(true))}>
        <Icon className="size-3.5" />
      </Button>
      {asking && !hold && (
        <form
          role="alertdialog"
          aria-label="Confirm hold"
          onSubmit={confirm}
          className="absolute top-full right-0 z-50 mt-2 w-72 max-sm:-right-9 max-w-[calc(100vw-2rem)] space-y-2 rounded-lg border border-amber-200 bg-amber-50 p-3 text-sm text-amber-900 shadow-md dark:border-amber-500/30 dark:bg-amber-950 dark:text-amber-200"
        >
          <p>No new job starts. Running jobs continue.</p>
          <label className="flex items-center gap-1.5 text-xs">
            Reason
            <input className={`${inputClass} min-w-0 flex-1`} placeholder="optional, shown in the banner" value={reason} onChange={(e) => setReason(e.target.value)} />
          </label>
          <Failure error={error} />
          <div className="flex flex-wrap justify-end gap-2 whitespace-nowrap">
            <Button disabled={busy} onClick={() => setAsking(false)}>Keep the queue running</Button>
            <Button type="submit" active disabled={busy}>Hold the queue</Button>
          </div>
        </form>
      )}
    </div>
  );
}

/**
 * Across the top of every page while the queue is held: since when, how much is running and waiting across all hosts, the
 * reason given, and a Release button. With the drain (once the page has it): when the hosts are idle at the latest and each
 * running job against its cap, so the owner sees when a restart is safe.
 */
export function QueueBanner({ hold, jobs, drain }: { hold: QueueHold; jobs: Job[] | undefined; drain?: Drain | undefined }) {
  const { busy, error, run } = useQueueCall();
  const running = (jobs ?? []).filter((job) => job.state === "running" || job.state === "stopping").length;
  const waiting = (jobs ?? []).filter((job) => job.state === "queued" || job.state === "held").length;
  return (
    <div role="status" className="border-b border-amber-300 bg-amber-50 text-amber-900 dark:border-amber-800 dark:bg-amber-950 dark:text-amber-200">
      <div className="mx-auto flex max-w-7xl flex-wrap items-center gap-x-4 gap-y-2 px-6 py-2 text-sm">
        <span>
          Queue held since {clock(Date.parse(hold.since))}: {running} running, {waiting} waiting across all hosts
          {hold.reason && <span className="font-medium"> · {hold.reason}</span>}
        </span>
        <Button className="ml-auto" disabled={busy} onClick={() => void run(api.releaseQueue)}>Release</Button>
        <Failure error={error} />
      </div>
      {drain && <DrainView drain={drain} />}
    </div>
  );
}

/** What a restart waits for. The cap is the longest a job runs; most end sooner. */
function DrainView({ drain }: { drain: Drain }) {
  return (
    <div className="mx-auto max-w-7xl px-6 pb-2 text-xs">
      {drain.jobs.length === 0 ? (
        <p>Nothing is running: a restart loses no job.</p>
      ) : (
        <>
          {drain.jobs.some((job) => job.cap_s === 0) ? <p>No finite idle bound: a running job has no time cap.</p> : (
            <p>Hosts idle within {dur(drain.idle_in_s)} at the latest; most jobs end sooner.</p>
          )}
          <ul className="mt-1 space-y-0.5 tabular-nums">
            {drain.jobs.map((job) => (
              <li key={job.id}>{`${job.name} on ${job.host}: ${dur(job.running_s)}${job.cap_s === 0 ? ', no time cap' : ` of ${dur(job.cap_s)}, ${dur(job.left_s)} left`}`}</li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}
