import type { Host, Job } from "../api/api";
import { dur } from "../lib/format";
import { JobCell } from "./JobCell";
import { JobControls } from "./JobControls";
import { atCap, CapNote, pauseWord } from "./pause";
import { navigate } from "../lib/router";
import { queueCell } from "../lib/queueWait";
import { Badge, Card, Empty, Muted, Table, Td, stateTone, stateWord } from "./primitives";

export function StateBadge({ job }: { job: Pick<Job, "state" | "outcome" | "kind" | "pause_requested" | "pause" | "cleaning_up"> }) {
  return (
    <Badge tone={atCap(job) ? "bad" : stateTone(job.state, job.outcome)} dot>
      {pauseWord(job) ?? stateWord(job)}
    </Badge>
  );
}

/** A TLA or Quint size's expected length (the glossary's words); a container job declares none. */
const EXPECTED = { small: "seconds to minutes", medium: "minutes to ~12 min", big: "an hour or more" } as Record<string, string>;

const QUEUE_HEAD = ["Job", "Expected"];
const FROZEN_HEAD = ["Job", "State", "Time", ""];

/** The jobs of one state, in the ledger's order of waiting: those without a position (none should be) last. */
const byPosition = (a: Job, b: Job) => (a.position ?? Infinity) - (b.position ?? Infinity) || a.id.localeCompare(b.id);

/**
 * The jobs that wait (queued and held), first in line first. Never hidden: with none it says so, in a card that keeps its height.
 * While the whole queue is held (`queueHeld`) that is the first thing every queued job waits for, whatever else it lacks.
 */
export function Queue({ jobs, hosts, pending, queueHeld }: { jobs: Job[] | undefined; hosts: Host[] | undefined; pending: boolean; queueHeld?: boolean | undefined }) {
  if (pending) return <div className="py-24 text-center text-sm text-zinc-500">Loading the queue…</div>;
  const byId = new Map(jobs?.map((job) => [job.id, job]));
  const rows = (jobs ?? []).filter((job) => job.state === "queued" || job.state === "held").sort(byPosition);
  return (
    <Card title="Queue" count={rows.length}>
      <Table id="queue-table" head={QUEUE_HEAD} className="table-fixed [&_th:last-child]:w-[46%] sm:[&_th:last-child]:w-[38%] max-sm:[&_th]:px-2">
        {rows.length === 0 ? (
          <Empty columns={QUEUE_HEAD.length}>The queue is empty</Empty>
        ) : (
          rows.map((job) => {
            const { reason, title } = queueCell(job, hosts, queueHeld, byId);
            // A job's own hold reason is any length: one line, and it always opens, as the line may cut it.
            const cut = job.state === "held" && Boolean(job.hold);
            return (
              <tr key={job.id} className="job-row cursor-pointer hover:bg-zinc-50/70 dark:hover:bg-zinc-800/30" data-job={job.id} onClick={() => navigate(`/jobs/${job.id}`)}>
                <Td className="max-sm:px-2">
                  <JobCell job={job} wide truncateIdentity />
                  {job.size && EXPECTED[job.size] && <Muted>{EXPECTED[job.size]}</Muted>}
                </Td>
                <Td className="max-sm:px-2">
                  <Muted className="tabular-nums">waiting {dur(job.queued_s_ago)}</Muted>
                  {reason && (title && (cut || title !== reason) ? (
                    <details className="text-xs text-zinc-600 dark:text-zinc-400" onClick={(event) => event.stopPropagation()}>
                      <summary title={title} className={`cursor-pointer list-none rounded underline decoration-dotted underline-offset-2 focus-visible:outline-2 focus-visible:outline-indigo-500${cut ? " block truncate" : ""}`}>{reason}</summary>
                      <div className="mt-1 wrap-anywhere">{title}</div>
                    </details>
                  ) : <Muted>{reason}</Muted>)}
                </Td>
              </tr>
            );
          })
        )}
      </Table>
    </Card>
  );
}

/** Stopped jobs, none of them waiting: frozen, paused, or at their cap. Hidden when there are none. */
export function Stopped({ title, jobs, onChanged, decision }: { title: string; jobs: Job[]; onChanged: () => void; decision?: boolean }) {
  const rows = [...jobs].sort((a, b) => a.id.localeCompare(b.id));
  if (rows.length === 0) return null;
  return (
    <Card title={title} count={rows.length} actions={decision && <Badge tone="bad">needs a decision</Badge>}>
      <Table head={FROZEN_HEAD} className="phone-table stopped-phone">
        {rows.map((job) => (
          <tr key={job.id} className="job-row cursor-pointer hover:bg-zinc-50/70 dark:hover:bg-zinc-800/30" data-job={job.id} onClick={() => navigate(`/jobs/${job.id}`)}>
            <Td>
              <JobCell job={job} />
            </Td>
            <Td>
              <StateBadge job={job} />
              <div className="mt-1">
                {job.cleaning_up ? null : job.state === "frozen" ? <Muted className="whitespace-nowrap">{job.note?.includes("frozen by load") && <div>{job.note}</div>}{`mem ${job.mem_gib.toFixed(1)} GiB kept`}</Muted> : atCap(job) ? <CapNote job={job} /> : <Muted className="whitespace-nowrap">{job.pause?.text ?? "at its checkpoint"}</Muted>}
              </div>
            </Td>
            <Td className="whitespace-nowrap text-base font-medium tabular-nums">{job.cleaning_up ? "—" : dur(job.elapsed_s)}</Td>
            <Td className="text-right" onClick={(e) => e.stopPropagation()}>
              <JobControls compact job={job} onChanged={onChanged} />
            </Td>
          </tr>
        ))}
      </Table>
    </Card>
  );
}
