// Small building blocks in the shadcn/ui manner (adapted from tlcq's ui.tsx): plain elements with Tailwind.
import clsx from "clsx";
import { useSyncExternalStore, type ButtonHTMLAttributes, type MouseEventHandler, type ReactNode } from "react";
import type { Job } from "../api/api";

// Match Tailwind's sm breakpoint when responsive tables change their column structure.
const phone = () => window.matchMedia?.("(width < 40rem)");
const onPhoneChange = (notify: () => void) => {
  const media = phone();
  media?.addEventListener("change", notify);
  return () => media?.removeEventListener("change", notify);
};
const isPhone = () => phone()?.matches ?? false;

export const usePhoneLayout = () => useSyncExternalStore(onPhoneChange, isPhone);

export type Tone = "neutral" | "good" | "bad" | "warn" | "info" | "accent";

const tones: Record<Tone, string> = {
  neutral: "bg-zinc-100 text-zinc-700 ring-zinc-200 dark:bg-zinc-800/60 dark:text-zinc-300 dark:ring-zinc-700",
  good: "bg-emerald-50 text-emerald-700 ring-emerald-200 dark:bg-emerald-500/10 dark:text-emerald-300 dark:ring-emerald-500/25",
  bad: "bg-red-50 text-red-700 ring-red-200 dark:bg-red-500/10 dark:text-red-300 dark:ring-red-500/25",
  warn: "bg-amber-50 text-amber-800 ring-amber-200 dark:bg-amber-500/10 dark:text-amber-300 dark:ring-amber-500/25",
  info: "bg-sky-50 text-sky-700 ring-sky-200 dark:bg-sky-500/10 dark:text-sky-300 dark:ring-sky-500/25",
  accent: "bg-indigo-50 text-indigo-700 ring-indigo-200 dark:bg-indigo-500/10 dark:text-indigo-300 dark:ring-indigo-500/25",
};

export function Badge({ tone = "neutral", children, dot }: { tone?: Tone; children: ReactNode; dot?: boolean }) {
  return (
    <span className={clsx("inline-flex items-center gap-1.5 rounded-md px-2 py-0.5 text-xs font-medium ring-1 ring-inset whitespace-nowrap", tones[tone])}>
      {dot && <span className="size-1.5 rounded-full bg-current" />}
      {children}
    </span>
  );
}

export function Button({ active, icon, className, ...rest }: ButtonHTMLAttributes<HTMLButtonElement> & { active?: boolean; icon?: boolean }) {
  return (
    <button
      type="button"
      className={clsx(
        "inline-flex items-center justify-center gap-1.5 rounded-md text-xs font-medium transition-colors",
        icon ? "size-7" : "h-7 px-2.5",
        "focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-500 disabled:pointer-events-none disabled:opacity-40",
        active
          ? "bg-indigo-600 text-white shadow-xs hover:bg-indigo-500"
          : "border border-zinc-200 bg-white text-zinc-700 shadow-xs hover:bg-zinc-50 hover:text-zinc-900 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-300 dark:hover:bg-zinc-800 dark:hover:text-white",
        className,
      )}
      {...rest}
    />
  );
}

export function Card({ title, count, actions, children }: { title: string; count?: ReactNode; actions?: ReactNode; children: ReactNode }) {
  return (
    <section aria-label={title} className="overflow-hidden rounded-xl border border-zinc-200 bg-white shadow-xs dark:border-zinc-800 dark:bg-zinc-900">
      <header className="flex flex-wrap items-center gap-2 border-b border-zinc-200 px-4 py-3 dark:border-zinc-800">
        <h2 className="text-sm font-semibold">{title}</h2>
        {count != null && (
          <span className="rounded-full bg-zinc-100 px-2 text-xs font-medium text-zinc-600 tabular-nums dark:bg-zinc-800 dark:text-zinc-400">{count}</span>
        )}
        <div className="ml-auto flex flex-wrap items-center gap-2">{actions}</div>
      </header>
      {children}
    </section>
  );
}

export const inputClass =
  "h-7 rounded-md border border-zinc-200 bg-white px-2 text-xs text-zinc-900 shadow-xs placeholder:text-zinc-400 focus-visible:outline-2 focus-visible:outline-indigo-500 dark:border-zinc-700 dark:bg-zinc-900 dark:text-zinc-100";

export const Muted = ({ children, className }: { children: ReactNode; className?: string }) => (
  <div className={clsx("text-xs text-zinc-500 dark:text-zinc-400", className)}>{children}</div>
);

/** The tone a job's state and outcome read in. */
export function stateTone(state: string, outcome: string | null): Tone {
  if (state === "running" || state === "frozen") return "info";
  if (state === "queued") return "neutral";
  if (state === "paused" || state === "stopping" || state === "held") return "warn";
  return outcome === "passed" ? "good" : outcome === "cancelled" ? "warn" : "bad";
}

/**
 * The word a job's state reads in: `pausing` only for a TLA or Quint job with a pause requested; any other job being stopped
 * (a container job, or a model check being cancelled) says `stopping`.
 */
export function stateWord(job: Pick<Job, "state" | "outcome" | "kind" | "pause_requested" | "cleaning_up">): string {
  if (job.cleaning_up) return "cleaning up";
  if (job.state === "ended") return job.outcome ?? "ended";
  return job.kind !== "container" && job.pause_requested && (job.state === "running" || job.state === "stopping") ? "pausing" : job.state;
}

/** A table of rows under a header row of column titles. */
export function Table({ head, id, sort, compact, className, children }: { head: ReactNode[]; id?: string; sort?: { column: number; direction: "ascending" | "descending" }; compact?: boolean; className?: string; children: ReactNode }) {
  return (
    <div className="overflow-x-auto overflow-y-hidden">
      <table id={id} className={clsx("w-full text-left text-sm", className)}>
        <thead>
          <tr className="border-b border-zinc-200 bg-zinc-50/80 dark:border-zinc-800 dark:bg-zinc-900/60">
            {head.map((h, i) => (
              <th key={i} aria-sort={sort?.column === i ? sort.direction : undefined} className={clsx("py-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase dark:text-zinc-400", compact ? "px-1.5" : "px-3.5 whitespace-nowrap")}>
                {h}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="divide-y divide-zinc-100 dark:divide-zinc-800">{children}</tbody>
      </table>
    </div>
  );
}

export const Td = ({ children, className, onClick, colSpan }: { children?: ReactNode; className?: string; onClick?: MouseEventHandler<HTMLTableCellElement>; colSpan?: number }) => (
  <td className={clsx("px-3.5 py-3 align-top", className)} onClick={onClick} colSpan={colSpan}>
    {children}
  </td>
);

/** An empty table's one centred line, in a row tall enough that the card keeps its height. */
export const Empty = ({ columns, children }: { columns: number; children: ReactNode }) => (
  <tr>
    <td colSpan={columns} className="px-4 py-10 text-center text-sm text-zinc-500 dark:text-zinc-400">
      {children}
    </td>
  </tr>
);
