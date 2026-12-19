import type { StealPlaceholderView } from "../api/api";

/** Local steal placeholders reserving host capacity for remote peer jobs. */
export function StealPlaceholders({
  placeholders,
}: {
  placeholders: StealPlaceholderView[] | undefined;
}) {
  if (!placeholders || placeholders.length === 0) return null;
  return (
    <section
      aria-label="Steal placeholders"
      className="mx-auto max-w-7xl space-y-1.5 px-6 pt-3 max-sm:px-3"
    >
      {placeholders.map((ph) => (
        <div
          key={ph.placeholder_id}
          className="flex flex-wrap items-center gap-x-2 gap-y-0.5 rounded-lg border border-indigo-200 bg-indigo-50/50 px-3 py-2 text-xs text-zinc-700 dark:border-indigo-900 dark:bg-indigo-950/30 dark:text-zinc-300"
        >
          <span className="font-semibold text-indigo-900 dark:text-indigo-200">
            stealing from {ph.peer_name}:
          </span>
          <span className="font-medium text-zinc-900 dark:text-zinc-100">
            {ph.project} / {ph.job_name}
          </span>
          {ph.branch && (
            <span className="rounded bg-zinc-100 px-1 py-0.5 font-mono text-[11px] dark:bg-zinc-800">
              {ph.branch}
            </span>
          )}
          <span className="text-zinc-500 dark:text-zinc-400">
            · {ph.kind}, {ph.cpus}c, {ph.memory_mib} MiB on {ph.host}
          </span>
          <span className="rounded bg-indigo-100 px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide text-indigo-900 dark:bg-indigo-900/60 dark:text-indigo-200">
            {ph.stage}
          </span>
        </div>
      ))}
    </section>
  );
}
