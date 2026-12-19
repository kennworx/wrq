import type { ElasticGroupTarget } from "../api/generated/apiClient";

/** Compact banner showing dry-run elastic group sizing targets when `[[elastic]]` groups are configured. */
export function ElasticTargets({ targets }: { targets: ElasticGroupTarget[] | undefined }) {
  if (!targets || targets.length === 0) return null;
  return (
    <section
      aria-label="Elastic sizing targets"
      className="mx-auto max-w-7xl px-6 pt-3 max-sm:px-3"
    >
      <div className="flex flex-wrap gap-2">
        {targets.map((target) => (
          <div
            key={target.group}
            className="flex flex-wrap items-center gap-x-2 gap-y-0.5 rounded-lg border border-sky-200 bg-sky-50/80 px-3 py-1.5 text-xs text-sky-950 dark:border-sky-900/70 dark:bg-sky-950/40 dark:text-sky-100"
          >
            <span className="font-semibold">{target.group}</span>
            <span className="rounded bg-sky-200/80 px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide text-sky-900 dark:bg-sky-900 dark:text-sky-200">
              {target.dry_run ? "dry-run" : "live"}
            </span>
            <span>
              desired <strong>{target.desired_hosts}</strong>/{target.max_hosts}
              {" "}
              (serving {target.serving_hosts}
              {target.draining_hosts > 0 ? `, draining ${target.draining_hosts}` : ""})
            </span>
            <span className="text-sky-800/80 dark:text-sky-200/80">
              unmet {target.unmet_jobs} · {target.host_hours_used_today.toFixed(1)}/{target.max_host_hours_per_day}h
              {target.spending_cap_reached ? " (cap reached)" : ""} · {target.reason}
            </span>
          </div>
        ))}
      </div>
    </section>
  );
}
