import { ChartLine, ChevronLeft, ChevronRight, ScrollText } from "lucide-react";
import { useEffect, useState } from "react";
import { newestEnded, type HistoryJob, type Job } from "../api/api";
import { useEndedHistoryQuery, useModelDetail } from "../api/queries";
import { ago, count, dur, gibText, slot, writtenText } from "../lib/format";
import { JobCell } from "../components/JobCell";
import { navigate } from "../lib/router";
import { Badge, Button, Card, Empty, Muted, Table, Td, stateTone, usePhoneLayout } from "../components/primitives";

/** Rows on a page; the API cuts the pages (`limit` and `offset`). */
const PAGE = 10;

/** What an outcome means when the badge alone does not say it; the job's own note follows the colon. */
function explain(job: HistoryJob): string | null {
  const lead =
    job.outcome === "passed" && job.kind !== "container"
      ? job.expected ? `as expected: ${job.expected}` : "as expected"
      : job.outcome === "unexpected"
        ? "not the expected result"
        : job.outcome === "timeout"
          ? "time cap reached"
          : job.outcome === "oom"
            ? "out of memory"
            : null;
  return [lead, job.note].filter(Boolean).join(": ") || null;
}

const goto = (job: Job) => (e: { stopPropagation: () => void }) => {
  e.stopPropagation();
  navigate(`/jobs/${job.id}`);
};

function EndedRow({ job, narrow }: { job: HistoryJob; narrow: boolean }) {
  const tla = useModelDetail(job);
  const p = tla?.progress;
  const why = explain(job);
  const endedAt = job.ended_at == null ? null : (
    <>
      <div>{new Date(job.ended_at).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}</div>
      <Muted>{ago(Date.parse(job.ended_at))}</Muted>
    </>
  );
  return (
    <tr className="job-row cursor-pointer hover:bg-zinc-50/70 dark:hover:bg-zinc-800/30" data-job={job.id} onClick={() => navigate(`/jobs/${job.id}`)}>
      <Td>
        <JobCell job={job} />
        {narrow && p && <Muted className="mt-1">{count(p.distinct)} distinct · depth {p.depth}</Muted>}
      </Td>
      <Td>
        <div className="flex items-center gap-1.5 whitespace-nowrap max-sm:flex-col max-sm:items-start max-sm:[&>span]:max-w-full">
          <Badge tone={stateTone("ended", job.outcome)} dot>
            <span className="max-sm:min-w-0 max-sm:wrap-anywhere">{job.outcome ?? "ended"}</span>
          </Badge>
          {job.exit_code != null && <span className="text-xs text-zinc-500 tabular-nums dark:text-zinc-400">exit {job.exit_code}</span>}
        </div>
        {why && <Muted className="mt-1 max-w-72 break-words">{why}</Muted>}
      </Td>
      <Td className="whitespace-nowrap tabular-nums">
        <div className="text-base font-medium">{dur(job.elapsed_s)}</div>
        <Muted>{slot(job)}</Muted>
        <Muted>peak memory {gibText(job.peak_mem_gib)}</Muted>
        <Muted>written {writtenText(job.written_bytes)}</Muted>
        {narrow && endedAt && <div className="mt-1 text-xs">{endedAt}</div>}
      </Td>
      {!narrow && <Td className="whitespace-nowrap tabular-nums">
        {p ? (
          <>
            <div>
              <span className="text-base font-medium">{count(p.distinct)}</span> <span className="text-xs text-zinc-500">distinct</span>
            </div>
            <Muted>depth {p.depth}</Muted>
          </>
        ) : (
          <span className="text-zinc-400">—</span>
        )}
      </Td>}
      {!narrow && <Td className="whitespace-nowrap tabular-nums">
        {endedAt ?? <span className="text-zinc-400">—</span>}
      </Td>}
      <Td className="text-right whitespace-nowrap">
        <div className="flex justify-end gap-1">
          {job.kind !== "container" && (
            <Button icon aria-label="Chart" title="Chart" onClick={goto(job)}>
              <ChartLine className="size-3.5" />
            </Button>
          )}
          <Button icon aria-label="Log" title="Log" onClick={goto(job)}>
            <ScrollText className="size-3.5" />
          </Button>
        </div>
      </Td>
    </tr>
  );
}

const HEAD = ["Job", "Outcome", "Duration", "States", "Ended", ""];

/**
 * Every job that has ended, newest first, a page at a time. Refresh when the newest ended job or ended count changes, including
 * when the bounded poll already holds 100 ended jobs. Nothing is read before the first poll lands.
 */
export function Ended({ jobs }: { jobs: Job[] | undefined }) {
  const [page, setPage] = useState(0);
  const narrow = usePhoneLayout();
  const head = narrow ? ["Job", "Outcome", "Duration", ""] : HEAD;
  const endedNow = (jobs ?? []).filter((job) => job.state === "ended").length;
  const list = useEndedHistoryQuery(endedNow, page, PAGE, newestEnded(jobs), jobs !== undefined);
  const total = list.data?.total ?? 0;
  const pages = Math.max(1, Math.ceil(total / PAGE));
  const at = Math.min(page, pages - 1);
  // Retention can shorten the list under the page shown: go to the last page that is left.
  useEffect(() => {
    if (page > pages - 1) setPage(pages - 1);
  }, [page, pages]);
  if (list.isError) return <p>Could not load ended jobs: {list.error.message}</p>;
  if (list.isPending) return <p>Loading…</p>;
  const from = at * PAGE;
  const rows = list.data.jobs;
  return (
    <Card title="Ended jobs" count={total} actions={<span className="text-xs text-zinc-500 tabular-nums dark:text-zinc-400">page {at + 1} of {pages}</span>}>
      <Table className="phone-table ended-phone" head={head}>{rows.length === 0 ? <Empty columns={head.length}>No job has ended yet</Empty> : rows.map((job) => <EndedRow key={job.id} job={job} narrow={narrow} />)}</Table>
      <footer className="flex items-center justify-between border-t border-zinc-200 px-4 py-2 dark:border-zinc-800">
        <span className="text-xs text-zinc-500 tabular-nums dark:text-zinc-400">{rows.length === 0 ? "0" : `${from + 1}-${from + rows.length}`} of {total}</span>
        <div className="flex gap-1">
          <Button icon aria-label="Previous page" disabled={at === 0} onClick={() => setPage(at - 1)}>
            <ChevronLeft className="size-3.5" />
          </Button>
          <Button icon aria-label="Next page" disabled={at >= pages - 1} onClick={() => setPage(at + 1)}>
            <ChevronRight className="size-3.5" />
          </Button>
        </div>
      </footer>
    </Card>
  );
}
