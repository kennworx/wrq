import { Braces, Check, CircleAlert, CircleHelp, CirclePause, Container, Copy, GitBranch, GitFork, Handshake, Scale, Sigma, Split, ListOrdered } from "lucide-react";
import { useId, useState } from "react";
import { createPortal } from "react-dom";

/** The shared, named icons for job kinds and states. */
export const jobIcons = {
  container: { icon: Container, label: "Container job" },
  tla: { icon: Sigma, label: "TLA job" },
  quint: { icon: Braces, label: "Quint job" },
  forge: { icon: GitFork, label: "Forge CI job" },
  branch: { icon: GitBranch, label: "Git branch" },
  paused: { icon: CirclePause, label: "Paused job" },
  lent: { icon: Handshake, label: "Lent CPUs" },
  size: { icon: Scale, label: "Job size" },
  unknownSize: { icon: CircleHelp, label: "Unknown size" },
  priority: { icon: ListOrdered, label: "Job priority" },
  split: { icon: Split, label: "Split job" },
  copy: { icon: Copy, label: "Copy job id" },
} as const;

/** A consistently sized job icon. Hide it from assistive technology when paired with its label. */
export function JobIcon({ name, decorative = false }: { name: keyof typeof jobIcons; decorative?: boolean }) {
  const { icon: Icon, label } = jobIcons[name];
  return <Icon role={decorative ? undefined : "img"} aria-label={decorative ? undefined : label}
    aria-hidden={decorative || undefined} className="size-3 shrink-0" />;
}

/** Copy the full id without opening the surrounding job row. */
export function CopyJobId({ id }: { id: string }) {
  const [result, setResult] = useState("");
  const Icon = result === "Job id copied" ? Check : result ? CircleAlert : Copy;
  return <>
    <button type="button" aria-label="copy job id" title={result || "Copy job id"}
      className="inline-flex rounded text-zinc-500 hover:text-zinc-800 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-500 dark:text-zinc-400 dark:hover:text-zinc-100"
      onClick={async (event) => {
        event.stopPropagation();
        try { await navigator.clipboard.writeText(id); setResult("Job id copied"); }
        catch { setResult("Could not copy job id"); }
      }}><Icon aria-hidden="true" className="size-3 shrink-0" /></button>
    {result && <span role="status" className="sr-only">{result}</span>}
  </>;
}

type BadgeTone = "neutral" | "accent" | "info" | "warn" | "forge";
const colors: Record<BadgeTone, string> = {
  neutral: "text-zinc-700 dark:text-zinc-300",
  accent: "text-indigo-700 dark:text-indigo-300",
  info: "text-sky-700 dark:text-sky-300",
  warn: "text-amber-800 dark:text-amber-300",
  forge: "text-emerald-700 dark:text-emerald-300",
};

/** A compact, keyboard-accessible badge whose tooltip escapes scrolling tables. */
export function JobBadge({ name, label, tone, children }: { name: keyof typeof jobIcons; label: string; tone: BadgeTone; children?: string | number }) {
  const style = typeof children === "string"
    ? `gap-1 rounded-full border px-2 py-0.5 text-[11px] font-semibold ${tone === "forge" ? "border-emerald-400/30 bg-emerald-400/15" : "border-indigo-400/30 bg-indigo-400/15"}`
    : "gap-0.5 rounded text-xs tabular-nums";
  const id = useId();
  const [hover, setHover] = useState(false);
  const [focused, setFocused] = useState(false);
  const [position, setPosition] = useState({ top: 0, left: 0 });
  const place = (element: HTMLElement) => {
    const rect = element.getBoundingClientRect();
    setPosition({ top: Math.max(8, Math.min(rect.bottom + 4, window.innerHeight - 70)), left: Math.max(8, Math.min(rect.left, window.innerWidth - 300)) });
  };
  const open = hover || focused;
  return <>
    <button type="button" aria-label={label} aria-describedby={open ? id : undefined}
      className={`inline-flex items-center ${style} focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-indigo-500 ${colors[tone]}`}
      onClick={(event) => event.stopPropagation()}
      onMouseEnter={(event) => { place(event.currentTarget); setHover(true); }} onMouseLeave={() => setHover(false)}
      onFocus={(event) => { place(event.currentTarget); setFocused(true); }} onBlur={() => setFocused(false)}>
      <JobIcon name={name} decorative />{children}
    </button>
    {open && createPortal(<span id={id} role="tooltip" style={{ top: position.top, left: position.left }} className="pointer-events-none fixed z-50 max-w-72 rounded bg-zinc-900 px-2 py-1 text-xs font-normal whitespace-normal text-white shadow dark:bg-zinc-100 dark:text-zinc-900">{label}</span>, document.body)}
  </>;
}
