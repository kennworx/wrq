import type { PeerQueueView } from "../api/api";

/** Read-only view of owner-pushed peer queues with project, job, and branch display names. */
export function PeerQueues({ peers }: { peers: PeerQueueView[] | undefined }) {
  if (!peers || peers.length === 0) return null;
  return (
    <section
      aria-label="Peer queues"
      className="mx-auto max-w-7xl space-y-2 px-6 pt-3 max-sm:px-3"
    >
      {peers.map((peer) => (
        <div
          key={peer.peer_id}
          className="rounded-lg border border-zinc-200 bg-white px-3 py-2 text-xs dark:border-zinc-800 dark:bg-zinc-900"
        >
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-semibold text-zinc-900 dark:text-zinc-100">
              Peer {peer.peer_name}
            </span>
            <span
              className={`rounded px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide ${
                peer.stale
                  ? "bg-amber-100 text-amber-900 dark:bg-amber-950 dark:text-amber-200"
                  : "bg-emerald-100 text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200"
              }`}
            >
              {peer.stale ? "stale" : "fresh"}
            </span>
            <span className="text-zinc-500 dark:text-zinc-400">
              {peer.entries.length} {peer.entries.length === 1 ? "queued job" : "queued jobs"}
            </span>
          </div>
          {peer.entries.length > 0 && (
            <ul className="mt-1.5 space-y-1">
              {peer.entries.map((entry) => (
                <li
                  key={entry.entry_id}
                  className="flex flex-wrap items-center gap-x-2 gap-y-0.5 text-zinc-700 dark:text-zinc-300"
                >
                  <span className="font-medium text-zinc-900 dark:text-zinc-100">
                    {entry.project}
                  </span>
                  <span>{entry.job_name}</span>
                  {entry.branch && (
                    <span className="rounded bg-zinc-100 px-1 py-0.5 font-mono text-[11px] dark:bg-zinc-800">
                      {entry.branch}
                    </span>
                  )}
                  <span className="text-zinc-500 dark:text-zinc-400">
                    {entry.kind} · {entry.platform} · {entry.cpus}c · {entry.memory_mib} MiB · cap {entry.timeout_secs}s · wait {entry.wait_secs}s
                  </span>
                </li>
              ))}
            </ul>
          )}
        </div>
      ))}
    </section>
  );
}
