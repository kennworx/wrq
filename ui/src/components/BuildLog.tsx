import { useLayoutEffect, useRef, useState } from "react";
import { type Job } from "../api/api";
import { useBuildLogQuery } from "../api/queries";
import { Card, Muted } from "./primitives";

export function imageBuildFailed(job: Job): boolean {
  return job.outcome === "error" && !!job.note?.startsWith("image build failed:");
}

/** Follow the newest window unless the reader has paged back. */
export function BuildLog({ id, live }: { id: string; live: boolean }) {
  const [from, setFrom] = useState<number | null>(null);
  const log = useRef<HTMLPreElement>(null);
  const { data, error } = useBuildLogQuery(id, from, live);
  useLayoutEffect(() => {
    if (log.current && from == null) log.current.scrollTop = log.current.scrollHeight;
  }, [data, from]);
  const end = data ? data.from + data.lines.length : 0;
  const button = "rounded border border-zinc-300 px-2 py-1 text-xs dark:border-zinc-700";
  return <div id="build-log">
    <Card title="Image build log" actions={data && <>
      {data.total > data.lines.length && <Muted>{data.from + 1}–{end} of {data.total}</Muted>}
      {data.from > 0 && <button type="button" className={button} onClick={() => setFrom(Math.max(0, data.from - data.lines.length))}>Earlier</button>}
      {end < data.total && <button type="button" className={button} onClick={() => setFrom(end)}>Later</button>}
      {from != null && <button type="button" className={button} onClick={() => setFrom(null)}>{live ? "Follow" : "Latest"}</button>}
    </>}>
      {data?.lines.length ? <pre ref={log} tabIndex={0} onScroll={(event) => {
        const pane = event.currentTarget;
        if (live && from == null && pane.scrollHeight - pane.scrollTop - pane.clientHeight > 20) setFrom(data.from);
      }} className="max-h-72 overflow-auto whitespace-pre-wrap wrap-anywhere bg-zinc-50 p-4 text-xs leading-5 text-zinc-800 dark:bg-zinc-950 dark:text-zinc-200">
        {data.lines.map((line, i) => <span key={data.from + i} className="block">build: {line}</span>)}
      </pre> : <div className="p-4"><Muted>{error?.message ?? (data ? (live ? "Waiting for build output…" : "No retained build output.") : "Loading…")}</Muted></div>}
    </Card>
  </div>;
}
