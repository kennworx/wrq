import type { ResourceFigures as Figures } from "../api/api";
import { writtenText } from "../lib/format";
import { Card } from "./primitives";

const cpu = (value: number) => value > 0 && value < 0.01 ? "<0.01 cores" : `${Number(value.toFixed(2))} ${value === 1 ? "core" : "cores"}`;
const seconds = (usec: number) => `${Number((usec / 1_000_000).toFixed(3))} s`;
const names = (attempts: number[]) => attempts.map((n) => `Attempt ${n + 1}`).join(", ");

export function ResourceFigures({ figures, unavailable }: { figures?: Figures; unavailable?: string }) {
  if (!figures && !unavailable) return null;
  return <Card title="Run figures">
    <div className="space-y-4 p-4 text-sm">
      {unavailable ? <p>{unavailable}</p> : figures && <>
        <section>
          <h3 className="font-semibold">Attempts</h3>
          {figures.attempts.length === 0 && <p>No attempt figures available.</p>}
          {figures.attempts.map(({ attempt, figures: f }) => <div key={attempt} className="mt-2">
            <h4 className="font-medium">Attempt {attempt + 1}</h4>
            {f ? <p>CPU mean {cpu(f.cpu_mean)} · median {cpu(f.cpu_median)} · p90 {cpu(f.cpu_p90)} · peak {cpu(f.cpu_peak)}<br />Memory peak {writtenText(f.memory_peak)} · throttled {seconds(f.throttled_usec)} · frozen {seconds(f.frozen_usec)}<br />{f.contended_share == null ? "no contention data" : `pool contended ${Math.round(f.contended_share * 100)}% of the run`}</p> : <p>Figures unavailable.</p>}
          </div>)}
        </section>
        <section>
          <h3 className="font-semibold">Aggregate across attempts</h3>
          <p>Raw samples only. Coverage: {figures.coverage}.</p>
          {figures.partial_attempts.length > 0 && <p>Partial: {names(figures.partial_attempts)}.</p>}
          {figures.missing_attempts.length > 0 && <p>Missing: {names(figures.missing_attempts)}.</p>}
          {figures.aggregate ? <p>CPU mean {cpu(figures.aggregate.cpu_mean)} · median {cpu(figures.aggregate.cpu_median)} · p90 {cpu(figures.aggregate.cpu_p90)} · peak {cpu(figures.aggregate.cpu_peak)}<br />Memory mean {writtenText(figures.aggregate.memory_mean)} · median {writtenText(figures.aggregate.memory_median)} · p90 {writtenText(figures.aggregate.memory_p90)} · peak {writtenText(figures.aggregate.memory_peak)}</p> : <p>No aggregate available.</p>}
        </section>
        <section>
          <h3 className="font-semibold">Last {figures.last_n_limit} eligible attempts</h3>
          <p>Across jobs with the same project and job name, for attempts that passed, failed or oom.</p>
          {figures.last_n ? <p>Median CPU p90 {cpu(figures.last_n.cpu_p90_median)} · maximum memory peak {writtenText(figures.last_n.memory_peak_max)}</p> : <p>No recent figures available, or no grouping key for this job.</p>}
        </section>
      </>}
    </div>
  </Card>;
}
