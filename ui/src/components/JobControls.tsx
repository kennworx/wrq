import { Pause, Play, Snowflake, Sun, X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { api, type Job, type ResumeBody, type Verb } from "../api/api";
import { useConfigQuery } from "../api/queries";
import { dur } from "../lib/format";
import { atCap, pauseKind, resumeSuggestion } from "./pause";
import { Button, Muted, inputClass } from "./primitives";

/** A control that stops or interrupts work asks first, in the page: the server trusts the LAN, as the CLI does. */
const CONFIRM: Partial<Record<Verb, { confirm: string; text: (id: string) => string }>> = {
  cancel: { confirm: "Cancel the job", text: (id) => `Cancel ${id}? It stops now, and a cancelled job cannot be resumed.` },
  pause: { confirm: "Pause at the next checkpoint", text: (id) => `Pause ${id} at its next checkpoint? It ends paused and keeps its checkpoint; resume continues it.` },
  freeze: { confirm: "Freeze the job", text: (id) => `Freeze ${id}? Its containers stop and its CPUs go back to the queue, but its memory stays taken.` },
};

/** The width of a row's confirmation prompt, and the gap it keeps from the viewport's edges, in px. */
const PROMPT_WIDTH = 288;
const GUTTER = 16;

/**
 * Where a row's prompt goes, in page coordinates: under the buttons `r`, its right edge on theirs, but never wider than the
 * viewport (`view` px wide) less a gutter on each side, and never outside it, whatever `r` is.
 */
export function promptPlace(r: { right: number; bottom: number }, view: number, scrollX: number, scrollY: number) {
  const width = Math.min(PROMPT_WIDTH, view - 2 * GUTTER);
  return { top: r.bottom + scrollY + 4, left: Math.max(GUTTER, Math.min(r.right, view - GUTTER) - width) + scrollX, width };
}

/** What a control looks like in a table row, where it is an icon. */
const ICON: Partial<Record<Verb, typeof X>> = { cancel: X, pause: Pause, freeze: Snowflake, unfreeze: Sun, release: Play };

/** A positive number typed into a form field, or why not; an empty field is `undefined`. */
function positive(label: string, text: string): number | undefined {
  if (text.trim() === "") return undefined;
  const n = Number(text);
  if (!Number.isFinite(n) || n <= 0) throw new Error(`${label} must be a positive number.`);
  return n;
}

/** Seconds in `minutes`, at least one: the server takes whole seconds. */
const seconds = (minutes: number) => {
  const s = Math.round(minutes * 60);
  if (s < 1) throw new Error("Timeout must be at least one second.");
  return s;
};

type SizeSpec = { cpus: number; memory_mib: number; time_cap_secs: number };
type SizeMap = Partial<Record<"small" | "medium" | "big", SizeSpec>>;

/** Extract the server's configured TLA/Quint sizes for this job's host (or the first host). */
function hostSizes(config: unknown, host: string | null): SizeMap | undefined {
  if (!config || typeof config !== "object") return undefined;
  const record = config as { hosts?: Array<{ host: string; config?: { sizes?: SizeMap } }>; config?: { sizes?: SizeMap } };
  if (Array.isArray(record.hosts)) {
    const matched = (host ? record.hosts.find((h) => h.host === host) : undefined) ?? record.hosts[0];
    return matched?.config?.sizes;
  }
  return record.config?.sizes;
}

/** Label a size option with the server's live CPUs, memory, and time cap when available. */
function sizeOptionLabel(size: "small" | "medium" | "big", spec: SizeSpec | undefined): string {
  if (!spec) return size;
  const gib = spec.memory_mib % 1024 === 0 ? `${spec.memory_mib / 1024} GiB` : `${(spec.memory_mib / 1024).toFixed(1)} GiB`;
  return `${size} (${spec.cpus} CPUs, ${gib}, ${dur(spec.time_cap_secs)})`;
}

/** Build the `wrq tla resume` CLI command matching the current form fields. */
function formatResumeCommand(id: string, resume: { size: string; timeout: string; memory: string }, fixedCpus: boolean): string {
  const parts = ["wrq tla resume", id];
  if (!fixedCpus && resume.size) parts.push(`--size ${resume.size}`);
  const timeoutRaw = resume.timeout.trim();
  if (timeoutRaw) {
    const minutes = Number(timeoutRaw);
    if (Number.isFinite(minutes) && minutes > 0) {
      if (Number.isInteger(minutes)) {
        parts.push(`--timeout ${minutes}m`);
      } else {
        const secs = Math.round(minutes * 60);
        if (secs >= 1) parts.push(`--timeout ${secs}s`);
      }
    }
  }
  const memoryRaw = resume.memory.trim();
  if (memoryRaw) {
    const gib = Number(memoryRaw);
    if (Number.isFinite(gib) && gib > 0) {
      parts.push(Number.isInteger(gib) ? `--memory ${gib}g` : `--memory ${Math.ceil(gib * 1024)}m`);
    }
  }
  return parts.join(" ");
}

/**
 * What an operator may do to a job, from its kind and state. Every active job, and a paused one
 * (whose cancel discards its checkpoint), can be cancelled; an active job has a priority, which only
 * a queued or held one takes; a TLA or Quint job can also freeze, pause, hold and resume (except after a failed resume).
 * `onChanged` runs after every call, even a refusal, so the page re-reads the job. Cancel is always the last button, as in tlcq.
 * `compact` is for a table row: no card around the controls and no priority field.
 */
export function JobControls({ job, onChanged, compact }: { job: Job; onChanged: () => void; compact?: boolean }) {
  const [asking, setAsking] = useState<Verb | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [priority, setPriority] = useState(String(job.priority));
  const [reason, setReason] = useState("");
  // A priority changed elsewhere (the CLI) replaces what the field shows; typing in between is kept until then.
  useEffect(() => setPriority(String(job.priority)), [job.priority]);
  // A cap stop's form is filled with the suggestion, also when the job page is open as the job reaches its cap; the owner's pause resumes as it is.
  const suggested = () => {
    const suggestion = atCap(job) ? resumeSuggestion(job) : {};
    return { size: suggestion.size ?? "", timeout: suggestion.timeout ? String(suggestion.timeout) : "", memory: "" };
  };
  const [resume, setResume] = useState(suggested);
  const stoppedAtCap = atCap(job);
  useEffect(() => {
    if (stoppedAtCap) setResume(suggested());
  }, [stoppedAtCap]);
  // In a table row the prompt leaves the card, whose overflow would clip it, and sits under the buttons. The rows move
  // (the tables refetch, the wrapper scrolls sideways), so while it is open the place is re-read on every frame.
  const buttons = useRef<HTMLDivElement>(null);
  const [place, setPlace] = useState({ top: 0, left: 0, width: 0 });
  useLayoutEffect(() => {
    if (!compact || !asking) return;
    let frame = 0;
    const follow = () => {
      if (buttons.current) {
        const next = promptPlace(buttons.current.getBoundingClientRect(), document.documentElement.clientWidth, window.scrollX, window.scrollY);
        setPlace((was) => (was.top === next.top && was.left === next.left && was.width === next.width ? was : next));
      }
      frame = requestAnimationFrame(follow);
    };
    follow();
    return () => cancelAnimationFrame(frame);
  }, [compact, asking]);

  // A paused job has ended at its checkpoint; cancelling it discards the checkpoint.
  const active = job.state !== "ended" && job.state !== "paused";
  const waiting = job.state === "queued" || job.state === "held";
  const model = job.kind !== "container";
  const kind = pauseKind(job);
  const canResume = Boolean(!job.cleaning_up && model && kind && kind !== "resume_failed");
  const config = useConfigQuery(canResume);
  if (job.cleaning_up || (!active && !(model && job.state === "paused"))) return null;

  /** Run one call, then re-read the job; a refusal is shown in the server's words. */
  async function run(call: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await call();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setAsking(null);
      setBusy(false);
      onChanged();
    }
  }
  const send = (verb: Verb, body?: ResumeBody | { reason: string }) => run(() => api.control(job.id, verb, body));
  /** A button for a control: one that asks first opens the prompt, the rest act at once. */
  const control = (verb: Verb, label: string, disabled = false) => {
    const Icon = compact ? ICON[verb] : undefined;
    return (
      <Button key={verb} disabled={busy || disabled} onClick={() => (CONFIRM[verb] ? setAsking(verb) : void send(verb))} {...(Icon ? { "aria-label": label, title: label, icon: true } : {})}>
        {Icon ? <Icon className="size-3.5" /> : label}
      </Button>
    );
  };

  const setNewPriority = (e: FormEvent) => {
    e.preventDefault();
    const n = Number(priority);
    if (priority.trim() === "" || !Number.isInteger(n)) return setError("Priority must be a whole number.");
    void run(() => api.priority(job.id, n));
  };
  const resumeNow = (e: FormEvent) => {
    e.preventDefault();
    let body: ResumeBody;
    try {
      const timeout = positive("Timeout", resume.timeout);
      const memory = positive("Memory", resume.memory);
      body = {
        ...(resume.size ? { size: resume.size as ResumeBody["size"] } : {}),
        ...(timeout !== undefined ? { timeout_secs: seconds(timeout) } : {}),
        ...(memory !== undefined ? { memory_mib: Math.ceil(memory * 1024) } : {}),
      };
    } catch (e) {
      return setError((e as Error).message);
    }
    void send("resume", body);
  };

  const prompt = asking && CONFIRM[asking];
  const confirmation = (p: NonNullable<typeof prompt>, verb: Verb) => (
    <div
      role="alertdialog"
      aria-label={`Confirm ${verb}`}
      style={compact ? { position: "absolute", zIndex: 20, ...place } : undefined}
      className="flex flex-wrap items-center gap-3 rounded-lg border border-amber-200 bg-amber-50 px-3 py-2 text-sm [overflow-wrap:anywhere] text-amber-900 shadow-md dark:border-amber-500/30 dark:bg-amber-950 dark:text-amber-200"
    >
      <span>{p.text(job.id)}</span>
      <span className="ml-auto flex flex-wrap justify-end gap-2 whitespace-nowrap">
        <Button disabled={busy} onClick={() => setAsking(null)}>Keep it as it is</Button>
        <Button active disabled={busy} onClick={() => void send(verb)}>{p.confirm}</Button>
      </span>
    </div>
  );
  const Wrapper = compact ? "div" : "section";
  const sizes = hostSizes(config.data, job.host);
  const resumePrefix = `wrq tla resume ${job.id}`;
  const liveResumeCommand = canResume ? formatResumeCommand(job.id, resume, job.checkpoint_workers != null) : null;
  const guidance =
    kind &&
    job.next_steps?.map((line) =>
      liveResumeCommand && (line === resumePrefix || line.startsWith(`${resumePrefix} `)) ? liveResumeCommand : line,
    );
  return (
    <Wrapper aria-label="controls" className={compact ? "space-y-2" : "space-y-3 rounded-xl border border-zinc-200 bg-white p-4 shadow-xs dark:border-zinc-800 dark:bg-zinc-900"}>
      {guidance && (
        <ul aria-label="What to do next" className="space-y-1 whitespace-pre-wrap wrap-anywhere text-left text-sm text-zinc-700 dark:text-zinc-300">
          {guidance.map((line) => <li key={line}>{line}</li>)}
        </ul>
      )}
      <div ref={buttons} className={compact ? "flex flex-wrap items-center justify-end gap-1" : "flex flex-wrap items-center gap-x-5 gap-y-2"}>
        {active && !compact && (
          <>
            <form noValidate className="flex items-center gap-1.5" onSubmit={setNewPriority}>
              <Field label="Priority">
                <input type="number" step={1} className={`${inputClass} w-20`} disabled={!waiting || busy} value={priority} onChange={(e) => setPriority(e.target.value)} title={waiting ? undefined : "Only a queued or held job can change priority."} />
              </Field>
              <Button type="submit" disabled={!waiting || busy}>Set priority</Button>
            </form>
          </>
        )}
        {model && job.state === "running" && (
          <>
            {control("freeze", "Freeze")}
            {control("pause", job.pause_requested ? "Pause requested" : "Pause", job.pause_requested)}
          </>
        )}
        {model && job.state === "frozen" && control("unfreeze", "Unfreeze")}
        {model && job.state === "queued" && (
          <span className="flex items-center gap-1.5">
            <Field label="Reason">
              <input className={`${inputClass} w-48`} placeholder="optional" value={reason} onChange={(e) => setReason(e.target.value)} />
            </Field>
            <Button disabled={busy} onClick={() => void send("hold", { reason })}>Hold</Button>
          </span>
        )}
        {model && job.state === "held" && (
          <>
            {control("release", "Release")}
            <Muted>{job.hold ? `Held: ${job.hold}` : "Held"}</Muted>
          </>
        )}
        {model && kind && kind !== "resume_failed" && (
          <form noValidate className="flex flex-wrap items-center gap-x-3 gap-y-2" onSubmit={resumeNow}>
            {job.checkpoint_workers == null && (
              <Field label="Size">
                <select className={inputClass} value={resume.size} onChange={(e) => setResume({ ...resume, size: e.target.value })}>
                  <option value="">{job.size ? `keep ${job.size}` : "keep"}</option>
                  {(["small", "medium", "big"] as const).map((size) => (
                    <option key={size} value={size}>{sizeOptionLabel(size, sizes?.[size])}</option>
                  ))}
                </select>
              </Field>
            )}
            <Field label="Timeout (minutes)">
              <input type="number" min={0} step="any" className={`${inputClass} w-24`} placeholder="keep" value={resume.timeout} onChange={(e) => setResume({ ...resume, timeout: e.target.value })} />
            </Field>
            <Field label="Memory (GiB)">
              <input type="number" min={0} step="any" className={`${inputClass} w-24`} placeholder="keep" value={resume.memory} onChange={(e) => setResume({ ...resume, memory: e.target.value })} />
            </Field>
            <Button type="submit" active disabled={busy}>Resume</Button>
            {atCap(job) && <Muted>{`Stopped at its cap: ${job.checkpoint_workers == null ? "a longer cap or a bigger size" : "a longer cap"} lets it go on. Suggested, filled in.`}</Muted>}
            <Muted>{job.checkpoint_workers == null ? "One worker per CPU of the size" : `Continues with ${job.checkpoint_workers} workers: TLC recovers only with the threads that wrote its checkpoint`}</Muted>
          </form>
        )}
        {job.state !== "stopping" && control("cancel", "Cancel")}
      </div>
      {prompt && asking && (compact ? createPortal(confirmation(prompt, asking), document.body) : confirmation(prompt, asking))}
      {error && <div role="alert" className="rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-sm text-red-700 dark:border-red-500/30 dark:bg-red-500/10 dark:text-red-300">{error}</div>}
    </Wrapper>
  );
}

const Field = ({ label, children }: { label: string; children: ReactNode }) => (
  <label className="flex items-center gap-1.5 text-xs text-zinc-500 dark:text-zinc-400">
    {label}
    {children}
  </label>
);
