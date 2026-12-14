import type { Host, Job } from "../api/api";
import { atCap, waitsForOwner } from "../components/pause";
import { Queue, Stopped } from "../components/Queue";
import { Running } from "../components/Running";

/** The front page: what runs now, what is frozen, what stopped at its cap and waits for a decision, what is paused, and what waits. Ended jobs are on the Ended jobs page. */
export function Front({ jobs, hosts, pending, onChanged, queueHeld }: { jobs: Job[] | undefined; hosts?: Host[] | undefined; pending: boolean; onChanged: () => void; queueHeld?: boolean }) {
  const all = jobs ?? [];
  const running = all.filter((job) => !job.cleaning_up && (job.state === "running" || job.state === "stopping")).sort((a, b) => a.id.localeCompare(b.id));
  return (
    <div className="space-y-5">
      {!pending && <Running jobs={running} onChanged={onChanged} />}
      {!pending && <Stopped title="Cleaning up" jobs={all.filter((job) => job.cleaning_up)} onChanged={onChanged} />}
      {!pending && <Stopped title="Frozen" jobs={all.filter((job) => job.state === "frozen")} onChanged={onChanged} />}
      {!pending && <Stopped title="At its cap" jobs={all.filter(atCap)} onChanged={onChanged} decision />}
      {!pending && <Stopped title="Paused" jobs={all.filter(waitsForOwner)} onChanged={onChanged} />}
      <Queue jobs={jobs} hosts={hosts} pending={pending} queueHeld={queueHeld} />
    </div>
  );
}
