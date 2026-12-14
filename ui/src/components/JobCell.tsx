import type { ReactNode } from "react";
import { CopyJobId, JobBadge } from "./jobIcons";
import type { Job } from "../api/api";
import { lastParts } from "../lib/format";

/** The priority a job of each kind gets when it declares none. */
const DEFAULT_PRIORITY: Record<Job["kind"], number> = { container: 100, tla: 50, quint: 50 };

/** The title line (project / name : branch) with optional inline copy button. */
export function JobTitle({ job, truncateIdentity, copyInTitle }: { job: Job; truncateIdentity?: boolean; copyInTitle?: boolean }) {
  const source = job.forgejo;
  const project = source?.forge_name ? `${source.forge_name}: ${source.project}` : source?.project ?? job.source.project;
  const branch = source ? source.ref : (job.source.branch ?? lastParts(job.source.worktree));
  const tail = branch && branch.length > 8 ? branch.slice(-8) : "";
  const start = tail ? branch!.slice(0, -8) : branch;
  const projectTitle = source ? `${source.forge} ${project}${source.commit ? ` @ ${source.commit}` : ""}${source.run != null ? ` · run ${source.run}` : ""}` : job.source.worktree;
  const labelClass = truncateIdentity ? "min-w-0 truncate" : "shrink-0";
  const projectText = source?.run_url
    ? <a href={source.run_url} title={projectTitle} onClick={(event) => event.stopPropagation()}>{project}</a>
    : <span title={projectTitle}>{project}</span>;
  return (
    <>
      <div className="flex min-w-0 items-center gap-1.5 whitespace-nowrap font-medium">
        <div className="flex min-w-0 items-baseline overflow-hidden">
          <span className={labelClass}>{projectText}</span><span className="shrink-0 whitespace-pre">{" / "}</span>
          <span className={labelClass} title={job.spec ? `${job.id} · ${job.spec}` : job.id}>{job.name}</span>
          {branch && <><span className="shrink-0 whitespace-pre">{" : "}</span><span title={branch} className={truncateIdentity ? "flex min-w-0 flex-1 overflow-hidden" : "flex min-w-0"}><span className="min-w-0 overflow-hidden text-ellipsis">{start}</span><span className="shrink-0">{tail}</span></span></>}
        </div>
        {copyInTitle && <CopyJobId key={job.id} id={job.id} />}
      </div>
      {job.cpu_rounding && <div className="text-xs text-zinc-500 dark:text-zinc-400">{job.cpu_rounding}</div>}
    </>
  );
}

/** The metadata badge row (host, kind/size, CI, priority, stats). */
export function JobMeta({
  job,
  split,
  borrowed,
  copyInTitle,
  hideKindAndBranch,
  leadingMeta,
  trailingMeta,
  className = "mt-1",
}: {
  job: Job;
  split?: string;
  borrowed?: string;
  copyInTitle?: boolean;
  hideKindAndBranch?: boolean;
  leadingMeta?: ReactNode;
  trailingMeta?: ReactNode;
  className?: string;
}) {
  const source = job.forgejo;
  const kindLabel = job.kind !== "container" ? job.kind.toUpperCase() : null;
  return (
    <div className={`${className} flex flex-wrap items-center gap-1.5 whitespace-nowrap text-zinc-500 dark:text-zinc-400`}>
      {leadingMeta}
      {hideKindAndBranch ? (
        <>
          {kindLabel && (
            <span className="inline-flex items-center rounded-full border border-indigo-400/30 bg-indigo-400/15 px-2 py-0.5 text-[11px] font-semibold text-indigo-700 dark:text-indigo-300">
              {job.size ? `${kindLabel} · ${job.size}` : kindLabel}
            </span>
          )}
          {source && (
            <span title="Forgejo CI job" className="inline-flex items-center rounded-full border border-emerald-400/30 bg-emerald-400/15 px-2 py-0.5 text-[11px] font-semibold text-emerald-700 dark:text-emerald-300">
              CI
            </span>
          )}
        </>
      ) : (
        <>
          <JobBadge name={job.kind} label={job.kind} tone={job.kind === "container" ? "neutral" : "accent"} />
          {job.size ? <JobBadge name="size" label={job.size} tone="info" /> : job.kind !== "container" && <JobBadge name="unknownSize" label="size unknown" tone="neutral" />}
        </>
      )}
      {job.priority !== DEFAULT_PRIORITY[job.kind] && <JobBadge name="priority" label={`priority ${job.priority}`} tone="warn" number={job.priority} />}
      {split && <JobBadge name="split" label={split} tone="warn" />}
      {borrowed && <JobBadge name="lent" label={borrowed} tone="warn" />}
      {!hideKindAndBranch && (source ? <JobBadge name="forgejo" label="Forgejo CI job" tone="neutral" /> : job.source.branch && <JobBadge name="branch" label={`branch ${job.source.branch}`} tone="neutral" />)}
      {!copyInTitle && <CopyJobId key={job.id} id={job.id} />}
      {trailingMeta}
    </div>
  );
}

/** The shared identity and icon row used wherever a job appears. */
export function JobCell({
  job,
  split,
  borrowed,
  wide,
  truncateIdentity,
  copyInTitle,
  hideKindAndBranch,
  leadingMeta,
  trailingMeta,
}: {
  job: Job;
  split?: string;
  borrowed?: string;
  wide?: boolean;
  truncateIdentity?: boolean;
  copyInTitle?: boolean;
  hideKindAndBranch?: boolean;
  leadingMeta?: ReactNode;
  trailingMeta?: ReactNode;
}) {
  return (
    <div className={wide ? "job-cell min-w-0" : "job-cell min-w-48 max-w-72"}>
      <JobTitle job={job} truncateIdentity={truncateIdentity} copyInTitle={copyInTitle} />
      <JobMeta
        job={job}
        split={split}
        borrowed={borrowed}
        copyInTitle={copyInTitle}
        hideKindAndBranch={hideKindAndBranch}
        leadingMeta={leadingMeta}
        trailingMeta={trailingMeta}
      />
    </div>
  );
}
