import { ArrowDownToLine, ChevronDown, ChevronUp, Download, Search } from "lucide-react";
import { memo, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import clsx from "clsx";
import { api, type LogSearch, type TailBatch } from "../api/api";
import { WIN, WindowCache, type LogLine } from "../lib/logCache";
import { Button, Card, inputClass } from "./primitives";

/** A fixed row height: the scroll height is then exactly `lines * ROW`, the whole log. */
const ROW = 20;
/** Rows rendered above and below the view. */
const OVERSCAN = 40;
/** Lines fetched ahead of the view, each way (one window). */
const PREFETCH = WIN;

type Hit = { q: string; result: LogSearch; cur: number };

/** A line that says it is an error: a level word, a Postgres or cargo error, a panic or a failing test. Whatever stream it came on. */
const ERROR_LINE = /^\S+ (ERROR|FATAL) |\b(ERROR|FATAL|PANIC):|^\s*error(\[E\d+\])?:|panicked at|\.\.\. FAILED\b|^\s*FAIL \[/;

/** An error colours a line red and `WARN` amber, read from the line's own text; the stream it came on says nothing. */
function levelClass(text: string | undefined): string {
  if (text === undefined) return "";
  if (ERROR_LINE.test(text)) return "text-red-600 dark:text-red-400";
  return /^\S+ WARN /.test(text) ? "text-amber-600 dark:text-amber-400" : "";
}

/** Muted colours for the service tags (never red or amber, which mean error and warning). */
const TAG_COLOURS = ["text-sky-600 dark:text-sky-400", "text-emerald-600 dark:text-emerald-400", "text-violet-600 dark:text-violet-400", "text-teal-600 dark:text-teal-400", "text-fuchsia-600 dark:text-fuchsia-400"];
function tagClass(service: string): string {
  let h = 0;
  for (const c of service) h = (h * 31 + c.charCodeAt(0)) % 997;
  return TAG_COLOURS[h % TAG_COLOURS.length]!;
}

/** One line: a number and its text on one row, cut with an ellipsis (not wrapped) when it is too long. */
const Row = memo(function Row({ i, line, focus, mark, visible, named }: { i: number; line: LogLine | undefined; focus: boolean; mark: boolean; visible: boolean; named: boolean }) {
  const text = line?.text;
  return (
    <div
      className={clsx(
        "log-row flex font-mono text-xs",
        focus ? "bg-amber-200 dark:bg-amber-500/30" : mark ? "bg-amber-100 dark:bg-amber-500/10" : "hover:bg-zinc-50 dark:hover:bg-zinc-800/40",
        text?.includes("[step ") && "border-t border-indigo-300 font-semibold dark:border-indigo-800",
        levelClass(text),
      )}
      style={{ height: ROW, lineHeight: `${ROW}px`, visibility: visible ? "visible" : "hidden" }}
      data-line={i + 1}
      data-index={i}
      data-loading={text === undefined ? "" : undefined}
      data-hit={focus ? "current" : mark ? "match" : undefined}
    >
      <span className="w-16 shrink-0 pr-3 text-right text-zinc-400 tabular-nums select-none dark:text-zinc-500">{i + 1}</span>
      <span className="w-12 shrink-0 text-zinc-400">{line?.stream}</span>
      {named && (
        <span className={clsx("w-20 shrink-0 truncate pr-2", line?.service ? tagClass(line.service) : "")} title={line?.service} data-service={line?.service || undefined}>
          {line?.service}
        </span>
      )}
      <span className="min-w-0 flex-1 overflow-hidden pr-3 text-ellipsis whitespace-nowrap" title={text}>
        {text ?? <span className="text-zinc-300 dark:text-zinc-600">…</span>}
      </span>
    </div>
  );
});

/**
 * A windowed log viewer. The scroller holds a spacer `total * ROW` tall (so its
 * scrollbar is the whole log) and, inside it, only the rows in view plus an
 * overscan. Lines come from a small cache of 200-line windows fetched from the
 * server as the view moves; a live job's tail arrives over SSE and is appended
 * to the cache.
 */
export function LogViewer({ jobId, live, state, jumpTo, service, sidecars = [], attempt }: { jobId: string; live: boolean; state: string; jumpTo: { line: number; serial: number } | null; service?: string; sidecars?: string[]; attempt?: number }) {
  const elementId = (id: string) => attempt == null ? id : `${id}-attempt-${attempt}`;
  const [cache] = useState(() => new WindowCache());
  const inflight = useRef(new Map<number, AbortController>());
  const scroller = useRef<HTMLDivElement>(null);
  const [total, setTotal] = useState<number | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [staleAsOf, setStaleAsOf] = useState<number | null>(null);
  const [retry, setRetry] = useState(0);
  const [loadedSnapshot, setLoadedSnapshot] = useState<string | null>(null);
  const tailFrom = useRef(0);
  const lastSequence = useRef<number | undefined>(undefined);
  const [, setVersion] = useState(0);
  const bump = useCallback(() => setVersion((v) => v + 1), []);
  const [top, setTop] = useState(0);
  const [height, setHeight] = useState(560);
  const [following, setFollowing] = useState(live);
  const [tailing, setTailing] = useState(false);
  const [focus, setFocus] = useState<number | null>(null);
  const [jump, setJump] = useState("");
  const [query, setQuery] = useState("");
  const [hit, setHit] = useState<Hit | null>(null);
  const [searching, setSearching] = useState(false);
  const searchGeneration = useRef(0);
  const [marks, setMarks] = useState<ReadonlySet<number>>(new Set());
  const jumped = useRef<number | null>(null);
  const [stdout, setStdout] = useState(true);
  const [stderr, setStderr] = useState(true);
  // The service shown: all of them (""), or one. A job with sidecars opens on the service that runs its command.
  const [only, setOnly] = useState(sidecars.length > 0 && service ? service : "");
  const [counts, setCounts] = useState<Record<string, number>>({});
  const [named, setNamed] = useState(false);
  const stream = (stdout && stderr ? "" : `&stream=${stdout ? "stdout" : stderr ? "stderr" : "none"}`) + (only ? `&service=${encodeURIComponent(only)}` : "");
  const ended = state === "ended" || state === "paused";
  const snapshot = `${stream}:${ended}`;
  const linesOf = (p: TailBatch) => {
    // An older coordinator sends no services: the lines then have none, and the page shows no tag.
    if (p.services?.some(Boolean)) setNamed(true);
    if (p.service_counts) setCounts(p.service_counts);
    return p.lines.map((text, i) => ({ text, stream: p.streams[i] ?? "marker", service: p.services?.[i] ?? "" }));
  };

  // The first window tells the total, and where the live tail starts.
  useEffect(() => {
    const ac = new AbortController();
    cache.clear();
    setTotal(null);
    setError(null);
    setStaleAsOf(null);
    setLoadedSnapshot(null);
    setHit(null);
    setMarks(new Set());
    tailFrom.current = 0;
    lastSequence.current = undefined;
    (attempt == null ? api.log(jobId, 0, WIN, stream, ac.signal) : api.attemptLog(jobId, attempt, 0, WIN, stream, ac.signal))
      .then((p) => {
        cache.put(0, linesOf(p));
        setStaleAsOf(p.stale_as_of ?? null);
        tailFrom.current = p.total;
        setTotal(p.total);
        setLoadedSnapshot(snapshot);
      })
      .catch((e: Error) => { if (e.name !== "AbortError") setError(e.message); });
    return () => {
      ac.abort();
      for (const request of inflight.current.values()) request.abort();
      inflight.current.clear();
    };
  }, [jobId, attempt, cache, stream, snapshot, retry]);

  // The live tail: server-sent batches appended to the cache; reconnects from the last line held.
  const ready = total !== null && loadedSnapshot === snapshot;
  useEffect(() => {
    if (!live || !ready) return;
    let es: EventSource | undefined;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let dead = false;
    const open = () => {
      es = new EventSource(api.tail(jobId, tailFrom.current, stream, lastSequence.current));
      es.onopen = () => setTailing(true);
      es.onmessage = (m) => {
        const b = JSON.parse(m.data as string) as TailBatch;
        if (b.reset) {
          for (const ac of inflight.current.values()) ac.abort();
          inflight.current.clear();
          cache.clear();
        }
        cache.append(b.from, linesOf(b));
        lastSequence.current = b.sequences.at(-1) ?? lastSequence.current;
        tailFrom.current = b.from + b.count;
        setTotal((t) => b.reset ? b.total : Math.max(t ?? 0, b.total));
        bump();
      };
      es.onerror = () => {
        es?.close();
        setTailing(false);
        if (!dead) timer = setTimeout(open, 1000);
      };
    };
    open();
    return () => {
      dead = true;
      clearTimeout(timer);
      es?.close();
    };
  }, [jobId, live, ready, cache, bump, stream]);

  // The window of lines in view, and the windows to hold: those in view plus a prefetch margin.
  const n = total ?? 0;
  const first = Math.floor(top / ROW);
  const last = Math.min(n, Math.ceil((top + height) / ROW));
  const renderFrom = Math.max(0, first - OVERSCAN);
  const renderTo = Math.min(n, last + OVERSCAN);
  const loW = Math.floor(Math.max(0, first - PREFETCH) / WIN);
  const hiW = n === 0 ? -1 : Math.floor(Math.min(n - 1, last + PREFETCH) / WIN);

  useEffect(() => {
    if (!ready) return;
    const keep = new Set<number>();
    for (let w = loW; w <= hiW; w++) keep.add(w);
    for (const [w, ac] of inflight.current) if (!keep.has(w)) (ac.abort(), inflight.current.delete(w));
    for (const w of keep) {
      cache.touch(w);
      if (error || cache.complete(w, n) || inflight.current.has(w)) continue;
      const ac = new AbortController();
      inflight.current.set(w, ac);
      (attempt == null ? api.log(jobId, w * WIN, WIN, stream, ac.signal) : api.attemptLog(jobId, attempt, w * WIN, WIN, stream, ac.signal))
        .then((p) => {
          cache.put(w, linesOf(p));
          setStaleAsOf(p.stale_as_of ?? null);
          setTotal((t) => Math.max(t ?? 0, p.total));
          inflight.current.delete(w);
          bump();
        })
        .catch((e: Error) => {
          if (e.name === "AbortError") return;
          if (attempt != null) { inflight.current.delete(w); setError(e.message); return; }
          // Retry later, not at once: the effect re-runs on every render.
          setTimeout(() => {
            inflight.current.delete(w);
            bump();
          }, 2000);
        });
    }
    cache.trim(keep);
  });

  // Follow: stay at the end as it grows.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el || !following) return;
    el.scrollTop = el.scrollHeight;
    setTop(el.scrollTop);
  }, [following, total]);

  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const ro = new ResizeObserver(() => setHeight(el.clientHeight));
    ro.observe(el);
    setHeight(el.clientHeight);
    return () => ro.disconnect();
  }, []);

  const unfollow = () => setFollowing(false);
  const onScroll = () => {
    const el = scroller.current!;
    setTop(el.scrollTop);
    if (following && el.scrollHeight - el.scrollTop - el.clientHeight > ROW) unfollow();
  };

  /** Scroll so line `i` (0-based) sits in the middle, and mark it. */
  const goTo = (i: number) => {
    const el = scroller.current;
    if (!el || n === 0) return;
    const line = Math.max(0, Math.min(n - 1, i));
    setFollowing(false);
    setFocus(line);
    el.scrollTop = line * ROW - (el.clientHeight - ROW) / 2;
    setTop(el.scrollTop);
  };

  const doJump = () => {
    const v = Number.parseInt(jump, 10);
    if (Number.isFinite(v)) goTo(v - 1);
  };

  useEffect(() => {
    if (jumpTo && jumped.current !== jumpTo.serial && stream !== "") {
      setStdout(true);
      setStderr(true);
      setOnly("");
    } else if (jumpTo && ready && n > 0 && jumped.current !== jumpTo.serial) {
      goTo(jumpTo.line);
      jumped.current = jumpTo.serial;
    }
  }, [jumpTo, total, stream, ready]);

  const doSearch = () => {
    const q = query.trim();
    const generation = ++searchGeneration.current;
    setFocus(null);
    if (!q) {
      setSearching(false);
      setHit(null);
      setMarks(new Set());
      return;
    }
    setSearching(true);
    setStdout(true);
    setStderr(true);
    setOnly("");
    api
      .search(jobId, q)
      .then((result) => {
        if (generation !== searchGeneration.current) return;
        setHit({ q, result, cur: -1 });
        setMarks(new Set(result.matches));
      })
      .catch(() => { if (generation === searchGeneration.current) setHit(null); })
      .finally(() => { if (generation === searchGeneration.current) setSearching(false); });
  };

  const step = (d: 1 | -1) => {
    if (!hit || hit.result.matches.length === 0) return;
    const m = hit.result.matches;
    const cur = hit.cur === -1 ? (d === 1 ? 0 : m.length - 1) : (hit.cur + d + m.length) % m.length;
    setHit({ ...hit, cur });
    goTo(m[cur]!);
  };

  const rows = [];
  for (let i = renderFrom; i < renderTo; i++) {
    const line = cache.get(i);
    rows.push(<Row key={i} i={i} line={line} visible={(line?.stream !== "stdout" || stdout) && (line?.stream !== "stderr" || stderr)} named={named} focus={focus === i} mark={marks.has(i)} />);
  }

  const matches = hit?.result.matches.length ?? 0;
  return (
    <Card
      title="Log"
      count={<span id={elementId("log-count")}>{error ? "unavailable" : total === null ? "loading…" : `${total} lines`}</span>}
      actions={
        <>
          {live && <span className="text-xs text-zinc-500 dark:text-zinc-400">{tailing ? "tail connected" : "tail connecting…"}</span>}
          {attempt == null && <><a id="log-raw" href={api.raw(jobId)} download className="inline-flex h-7 items-center gap-1.5 rounded-md border border-zinc-200 px-2.5 text-xs font-medium text-zinc-700 hover:bg-zinc-50 dark:border-zinc-700 dark:text-zinc-300 dark:hover:bg-zinc-800">
            <Download className="size-3.5" /> Raw
          </a>
          <a href={`${api.raw(jobId)}?stream=stdout`} download className="text-xs text-indigo-600 hover:underline dark:text-indigo-400">stdout</a>
          <a href={`${api.raw(jobId)}?stream=stderr`} download className="text-xs text-indigo-600 hover:underline dark:text-indigo-400">stderr</a></>}
        </>
      }
    >
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 border-b border-zinc-200 px-4 py-2 dark:border-zinc-800">
        <label><input type="checkbox" checked={stdout} onChange={(e) => { searchGeneration.current++; setSearching(false); setStdout(e.target.checked); }} /> stdout</label>
        <label title="What a process wrote to stderr; not necessarily an error"><input type="checkbox" checked={stderr} onChange={(e) => { searchGeneration.current++; setSearching(false); setStderr(e.target.checked); }} /> stderr</label>
        {sidecars.length > 0 && (
          <>
            <select id={elementId("log-service")} aria-label="Service" className={clsx(inputClass, "w-auto")} value={only} onChange={(e) => { searchGeneration.current++; setSearching(false); setOnly(e.target.value); }}>
              <option value="">all services</option>
              {service && <option value={service}>{service} (main)</option>}
              {sidecars.map((name) => <option key={name} value={name}>{name}</option>)}
            </select>
            {only === service && (
              <Button id={elementId("log-show-sidecars")} onClick={() => setOnly("")} title="Show the sidecars' lines">
                Show {sidecars.map((name) => `${name} ${counts[name] ?? 0}`).join(", ")} hidden
              </Button>
            )}
          </>
        )}
        <Button id={elementId("log-follow")} active={following} aria-pressed={following} onClick={() => setFollowing(!following)}>
          <ArrowDownToLine className="size-3.5" /> Follow
        </Button>
        <form
          className="flex flex-wrap items-center gap-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            doJump();
          }}
        >
          <input id={elementId("log-jump-input")} aria-label="Line number" type="number" min={1} placeholder="Line" className={clsx(inputClass, "w-24")} value={jump} onChange={(e) => setJump(e.target.value)} />
          <Button id={elementId("log-jump-go")} onClick={doJump}>
            Go to line
          </Button>
        </form>
        {attempt == null && <form
          className="flex flex-wrap items-center gap-1.5"
          onSubmit={(e) => {
            e.preventDefault();
            doSearch();
          }}
        >
          <input id="log-search-input" aria-label="Search the log" type="search" placeholder="Search the log" className={clsx(inputClass, "w-56")} value={query} onChange={(e) => setQuery(e.target.value)} />
          <Button id="log-search-go" onClick={doSearch}>
            <Search className="size-3.5" /> Search
          </Button>
          <Button id="log-search-prev" aria-label="Previous match" onClick={() => step(-1)} disabled={matches === 0} title="Previous match">
            <ChevronUp className="size-3.5" />
          </Button>
          <Button id="log-search-next" aria-label="Next match" onClick={() => step(1)} disabled={matches === 0} title="Next match">
            <ChevronDown className="size-3.5" />
          </Button>
          <span id="log-search-count" className="text-xs text-zinc-600 tabular-nums dark:text-zinc-300">
            {searching ? "searching…" : hit ? `${hit.result.total_matches} matches` : ""}
          </span>
          {hit && hit.cur >= 0 && (
            <span id="log-search-pos" className="text-xs text-zinc-500 tabular-nums">
              {hit.cur + 1} / {matches}
            </span>
          )}
          {hit && matches < hit.result.total_matches && <span className="text-xs text-zinc-500">(first {matches} reachable)</span>}
        </form>}
        <span id={elementId("log-stats")} className="ml-auto text-xs text-zinc-400 tabular-nums">
          {rows.length} rows · {cache.size} windows cached
        </span>
      </div>
      {staleAsOf != null && <p className="px-4 py-2 text-sm text-amber-700 dark:text-amber-400">Historical snapshot last confirmed {new Date(staleAsOf).toLocaleString()}; the host is unavailable and retention may have changed.</p>}
      {error && <div className="flex items-center gap-2 px-4 py-2"><p role="alert" className="text-sm text-red-600 dark:text-red-400">{error}</p>{attempt != null && <Button onClick={() => setRetry((value) => value + 1)}>Retry</Button>}</div>}
      <div
        id={elementId("log-scroller")}
        role="region"
        hidden={attempt != null && error != null}
        aria-label={attempt == null ? "Current log lines" : `Attempt ${attempt} log lines`}
        ref={scroller}
        tabIndex={0}
        className="relative h-[70vh] min-h-80 overflow-x-hidden overflow-y-scroll bg-white outline-none dark:bg-zinc-950"
        style={{ overflowAnchor: "none" }}
        onScroll={onScroll}
        onWheel={(e) => e.deltaY < 0 && unfollow()}
        onKeyDown={(e) => ["PageUp", "ArrowUp", "Home"].includes(e.key) && unfollow()}
      >
        <div style={{ height: n * ROW }} />
        <div className="absolute inset-x-0 top-0" style={{ transform: `translateY(${renderFrom * ROW}px)` }}>
          {rows}
        </div>
      </div>
    </Card>
  );
}
