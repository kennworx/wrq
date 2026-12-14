/** Lines a window holds: the unit the server is asked for. */
export const WIN = 200;
/** One line: its text, the stream it came on and the service that wrote it (empty for wrq's own markers). */
export type LogLine = { text: string; stream: string; service?: string };

/**
 * A few windows of a log, by window number. A window is an array of up to WIN
 * lines starting at line `number * WIN`; the last window of a growing log is
 * shorter and grows as the live tail appends to it.
 */
export class WindowCache {
  private wins = new Map<number, LogLine[]>();
  readonly max: number;
  constructor(max = 40) {
    this.max = max;
  }

  get(i: number): LogLine | undefined {
    return this.wins.get(Math.floor(i / WIN))?.[i % WIN];
  }

  /** Whether window `w` holds every line the log has of it, given `total` lines. */
  complete(w: number, total: number): boolean {
    return (this.wins.get(w)?.length ?? 0) >= Math.min(WIN, total - w * WIN);
  }

  /** Store a fetched window; a longer copy already here (grown by the tail) wins. */
  put(w: number, lines: LogLine[]) {
    const old = this.wins.get(w);
    this.wins.delete(w); // re-insert: the Map's order is the recency
    this.wins.set(w, old && old.length > lines.length ? old : lines);
  }

  /** Append tail lines to the windows that are here and contiguous with them; others are left to a fetch. */
  append(from: number, lines: LogLine[]) {
    for (let k = 0; k < lines.length; k++) {
      const i = from + k;
      const w = Math.floor(i / WIN);
      const off = i % WIN;
      let win = this.wins.get(w);
      if (!win) {
        if (off !== 0) continue;
        win = [];
        this.wins.set(w, win);
      }
      if (off > win.length) this.wins.delete(w); // a gap: refetch it
      else win[off] = lines[k]!;
    }
  }

  /** Drop the oldest windows beyond `max`, never one in `keep`. */
  trim(keep: ReadonlySet<number>) {
    for (const w of this.wins.keys()) {
      if (this.wins.size <= this.max) break;
      if (!keep.has(w)) this.wins.delete(w);
    }
  }

  touch(w: number) {
    const win = this.wins.get(w);
    if (win) {
      this.wins.delete(w);
      this.wins.set(w, win);
    }
  }

  get size() {
    return this.wins.size;
  }

  clear() {
    this.wins.clear();
  }
}
