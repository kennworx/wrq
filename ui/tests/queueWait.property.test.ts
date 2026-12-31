/*
 * The Queue's Expected cell (`src/queueWait.ts`, `src/waiting.ts`): the short cause and the detail that opens from it.
 * Rules (openspec/changes/short-queue-wait, `tests/queueHold.test.tsx`, the owner's decision of 2026-12-08): a CPU or memory
 * wait shows free and needed, "41+30" with a margin; any other blocker is named in its own words; no queue position, no
 * "Wait details", no trailing ".0"; a hold comes first, its reason never cut from the text; the detail keeps the full
 * sentences; a barred pool is never shown, and the tests pool is shown when both report equal room.
 *
 * The sentence prints CPU and memory figures whatever the job waits for, so they are the cause only when `waiting_for` names
 * CPUs or memory. The records are written from the facts of one wait as the Rust writers format them; the expected cell
 * comes from the facts alone.
 *
 * Limits: the Rust writers are ported, so a new wording is seen only once ported. Which of two eligible pools is shown is
 * stated only when both report their room. A job short by less than a tenth of a GiB is not covered. React rendering is not
 * observed, nor the page's one-line cut by style.
 */
import fc from "fast-check";
import { expect, test } from "vite-plus/test";
import { queueCell } from "../src/lib/queueWait";

const FIGURES = ["general", "tla", "counted", "measured", "memory", "margin", "lentMemory", "lentMargin", "nullReason"] as const;
const BLOCKERS = ["settling", "brake", "lentBrake", "load", "twoPools", "onePool", "ineligible", "tlaLent", "logs", "logsUnknown", "poolOrExclusive", "disk", "noDisk", "memoryHold", "earlier", "reserving", "reserved", "admission", "build", "words", "noHost", "bare"] as const;
const HOLDS = ["queueHold", "heldJob", "heldQueue", "buildOnly", "nothing"] as const;
const ALL = [...FIGURES, ...BLOCKERS, ...HOLDS];
type Kind = (typeof ALL)[number];

const facts = (kind: Kind) =>
  fc.record({
    kind: fc.constant(kind),
    // CPU figures are whole or tenths of a CPU, memory figures tenths of a GiB.
    need: fc.integer({ min: 1, max: 2000 }),
    free: fc.integer({ min: 0, max: 2000 }),
    margin: fc.integer({ min: 1, max: 600 }),
    secs: fc.integer({ min: 1, max: 600 }),
    variant: fc.integer({ min: 0, max: 59 }),
    word: fc.string({ unit: fc.constantFrom(..."abcdefgh -"), minLength: 1, maxLength: 40 }),
    sendsShort: fc.boolean(),
    lentState: fc.boolean(),
    obstacle: fc.integer({ min: 0, max: 89 }),
    plain: fc.boolean(),
    tie: fc.boolean(),
    second: fc.constantFrom("none" as const, "blank" as const, "other" as const),
  });
type Facts = ReturnType<typeof facts> extends fc.Arbitrary<infer T> ? T : never;

// ---- The records, as the Rust side writes them ----

const tenth = (t: number) => `${Math.floor(t / 10)}.${t % 10}`; // `waiting_numbers::gib` and `tenths`
const ledgerGib = (t: number) => String(t / 10); // `ledger::gib` prints no ".0"
const cpus = (n: number) => (n === 1 ? "CPU" : "CPUs");
const count = (h: Facts, t: number) => (t % 16) + (h.variant % 2); // a whole CPU count, 0..16
const HEAD = "#2 of 3, behind 1 job of higher priority";
const ACCOUNTING = "tests pool: 20 CPUs declared, 4 overbooked";
const STATE = "tests pool 99.0%, lent pool load unknown, 12 free lent CPUs";
const ESTIMATES = [
  [],
  ["— no cap and fewer than three durations"],
  ["the first ends in about 5m (cap 10m, ran 5m)", "expected start in about 6m20s (estimate from the cap)"],
  ["— disk space"],
];
const estimate = (h: Facts) => ESTIMATES[h.variant % 4]!;

function cpuFacts(h: Facts) {
  if (h.kind === "tla" || h.kind === "general") return { need: String(count(h, h.need) || 1), free: String(count(h, h.free)) };
  return { need: h.kind === "measured" ? ledgerGib(h.need) : String(count(h, h.need) || 1), free: ledgerGib(h.free) };
}

function cpuClauses(h: Facts, kind: Kind): string[] {
  const need = count(h, h.need) || 1;
  const held = "8 general CPUs held by 1 job";
  switch (kind) {
    case "tla":
      return [`needs ${need} TLA ${cpus(need)}`, `${count(h, h.free)} free of 16 TLA`, "8 TLA CPUs held by 1 job"];
    case "counted":
      return [`needs ${need} ${cpus(need)} declared`, `${tenth(h.free)} free of 200 in pool`, "0 of 0 TLA CPUs lent", held];
    case "measured":
      return [`needs ${tenth(h.need)} ${h.need === 10 ? "CPU" : "CPUs"} measured (8 declared)`, `${tenth(h.free)} free of 200 in pool`, "0 of 0 TLA CPUs lent", held];
    default:
      return [`needs ${need} ${cpus(need)}`, `${count(h, h.free)} free of 16 general`, "0 of 4 TLA CPUs lent", held];
  }
}

const marginForm = (kind: Kind) => kind === "margin" || kind === "lentMargin";

function memoryClauses(h: Facts): string[] {
  const need = !marginForm(h.kind)
    ? `needs ${tenth(h.need)} GiB`
    : h.variant % 2
      ? `needs ${tenth(h.need)} GiB declared plus ${tenth(h.margin)} GiB overrun margin`
      : `needs ${tenth(h.need)} GiB measured (${tenth(h.need + 10)} declared) plus ${tenth(h.margin)} GiB overrun margin`;
  return [need, `${tenth(h.free)} GiB free of 250.0 GiB`, "memory held by 1 job"];
}

/** A job with a tmpfs reserve writes its memory in MiB, with the declared split: `ledger::memory_wait_reason`. */
const splitMemory = (h: Facts) => (h.kind === "memory" || h.kind === "margin") && h.plain;
const mibs = (h: Facts) => ({ need: h.need * 7 + 700, free: h.free * 7, margin: h.margin, tmpfs: 1 + h.secs });
const splitNeed = (h: Facts) => `${mibs(h).need} MiB (${mibs(h).need - mibs(h).tmpfs} MiB + ${mibs(h).tmpfs} MiB tmpfs)`;
/** A size as `filesize` prints it for a MiB count: whole MiB under a GiB, else GiB to a tenth. */
const size = (mib: number) => (mib < 1024 ? `${mib} MiB` : `${Math.round((mib / 1024) * 10) / 10} GiB`);

const memoryReason = (h: Facts) =>
  splitMemory(h)
    ? marginForm(h.kind)
      ? `memory (${splitNeed(h)} counted plus ${mibs(h).margin} MiB overrun margin, ${mibs(h).free} MiB free of 16384 MiB)`
      : `memory (${splitNeed(h)} needed, ${mibs(h).free} MiB free of 16384 MiB)`
    : marginForm(h.kind)
    ? `memory (${ledgerGib(h.need)} GiB counted plus ${ledgerGib(h.margin)} GiB overrun margin, ${ledgerGib(h.free)} GiB free)`
    : `memory (${ledgerGib(h.need)} GiB needed, ${ledgerGib(h.free)} GiB free)`;

/** `client_waiting::short`: the clauses the API keeps, split outside parentheses. */
function apiShort(full: string): string {
  const clauses: string[] = [];
  let depth = 0;
  let start = 0;
  for (let i = 0; i < full.length; i++) {
    if (full[i] === "(") depth++;
    else if (full[i] === ")") depth = Math.max(0, depth - 1);
    else if (depth === 0 && full.startsWith("; ", i)) {
      clauses.push(full.slice(start, i));
      start = i + 2;
    }
  }
  clauses.push(full.slice(start));
  const prefixes = ["needs ", "the first ends ", "the first is past its typical end ", "expected start ", "— ", "queue held "];
  const kept = clauses.filter((c) => c.includes(" free of ") || (c.startsWith("memory ") && c.includes(" MiB tmpfs)")) || prefixes.some((p) => c.startsWith(p)));
  return (kept.length ? kept.join("; ") : full).slice(0, 512);
}

const room = (t: number) => `actual room ${tenth(t % 160)} of 16 [target 12.0 CPUs - busy 4.0 CPUs - ramp 0.0 CPUs - staged borrowers 0.0 CPUs]`;

/**
 * One pool's wait as `shared_cpu_wait` writes it, with the cell its obstacle asks for. A host that overbooks by load reports the
 * pool's room and puts the obstacle in the parentheses; any other (`plain`) writes the obstacle before them.
 */
function pool(h: Facts, name: "Tests" | "Lent", rooms: number, plain = false) {
  const free = `${ledgerGib(rooms % 160)} CPUs free`;
  // A reclaim moves lent borrowers into the tests pool without a capacity check, so more can be declared than it has.
  const declared = h.free % 25;
  const need = 1 + (h.need % 16);
  const thaw = h.variant % 2 ? "awaiting runner thaw confirmation" : "thaws at avg10 60%, now 70.0%";
  const held = h.variant % 3 ? `; load hold ${h.secs} s` : "";
  type Obstacle = readonly [string, RegExp];
  const either: ReadonlyArray<Obstacle> = [
    [`job frozen by load at avg10 99.0%${held}; ${thaw}`, exact(`${name}: frozen by load`)],
    ["job frozen on overload", exact(`${name}: frozen on overload`)],
    ["pool saturated, no freeze-ready job", exact(`${name}: saturated`)],
    ["admission brake holding at 99.0% load", exact(`${name} brake: 99% load`)],
    ["needs 24 CPUs, 16 available", new RegExp(`^${name}: needs 24\\D*16$`)],
  ];
  const byLoad: ReadonlyArray<Obstacle> = [
    ["", exact(`${name} pool: ${free}`)],
    [`waiting for 3f9a1c2b start confirmation`, exact(`${name}: start confirmation`)],
    [`ramping: clippy (4 CPUs, ${h.secs} s of 600 s left)`, exact(`${name} ramp: ${h.secs}s left`)],
    [`settling (${h.secs} s)`, exact(`${name} settling: ${h.secs}s left`)],
    [`pool load ${tenth(h.need)}% (admitting below 30%)`, new RegExp(`^${name}\\D*${escape(ledgerGib(h.need))}% load$`)],
  ];
  const byDeclaration: ReadonlyArray<Obstacle> = [
    [`counted CPU demand exceeds 16 CPUs`, exact(`${name}: counted demand full`)],
    [`needs ${need} CPUs`, exact(`${name}: needs ${need}, has ${declared < 16 ? 16 - declared : 0}`)],
  ];
  const obstacles = [...either, ...(plain ? byDeclaration : byLoad)];
  const [obstacle, expected] = obstacles[h.obstacle % obstacles.length]!;
  const count = `${declared} of 16 CPUs declared`;
  return { detail: plain ? `${obstacle} (${count})` : `${room(rooms)} (${count}${obstacle && `; ${obstacle}`})`, expected };
}

const escape = (s: string) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
const exact = (s: string) => new RegExp(`^${escape(s)}$`);

/** The words of a blocker the page knows nothing about: real ones and any others. */
const unknown = (h: Facts) =>
  [
    "platform linux/amd64 not supported",
    "host allow_privileged = true required",
    "kind not supported",
    "pinned to mac",
    "runner unavailable",
    "waiting for runner version switch",
    "waiting for image preparation",
    "waiting for 3f9a1c2b start confirmation",
    `memory ${h.need + 5} MiB (${h.need} MiB + 5 MiB tmpfs) above the ${["pool", "exclusive", "host memory"][h.secs % 3]} cap 1 MiB (job 3f9a1c2b)`,
    "waiting for a runner that supports fenced successors",
    `host ${h.word} gone`,
    "image pull failed (attempt 2 of 3; retrying)",
  ][h.variant % 12]!;

type Blocker = { reason: string; cell: RegExp };

function blocker(h: Facts): Blocker {
  const load = `${tenth(h.need)}%`;
  switch (h.kind) {
    case "settling":
      return { reason: `settling (${h.secs} s)`, cell: new RegExp(`^settling\\D*${h.secs} ?s\\D*$`) };
    case "brake":
      return { reason: `pool load ${load} (holding at 80%, releasing at 60%)`, cell: exact(`pool load ${ledgerGib(h.need)}%`) };
    case "lentBrake":
      return { reason: `lent pool load ${load} (holding at 80%, releasing at 60%); lent pool: 6 CPUs declared, 2 overbooked`, cell: exact(`pool load ${ledgerGib(h.need)}%`) };
    case "load":
      return { reason: `needs 4; tests pool: ${room(h.free)}; pool load ${load} (admitting below 30%)`, cell: new RegExp(`^Tests\\D*${escape(ledgerGib(h.need))}% load$`) };
    case "twoPools": {
      // Of two pools that report their room, the roomier one is shown, with its obstacle; the tests pool when equal.
      const lent = h.tie ? h.free : h.need;
      const [a, b] = [pool(h, "Tests", h.free), pool(h, "Lent", lent)];
      const cell = h.free % 160 >= lent % 160 ? a.expected : b.expected;
      return {
        reason: `${h.variant % 2 ? "needs 8; " : ""}tests pool: ${a.detail}; lent pool: ${b.detail}`,
        cell,
      };
    }
    case "onePool": {
      const only = pool(h, "Tests", h.free, h.plain);
      return { reason: `tests pool: ${only.detail}`, cell: only.expected };
    }
    case "ineligible": {
      // The barred pool may report the more room; the cell is still the pool that can take the job.
      const why = h.variant % 2 ? "CI lending disabled" : "CPU kind not eligible";
      const only = pool(h, "Tests", h.free, h.plain);
      return { reason: `tests pool: ${only.detail}; lent pool: ${h.plain ? why : `${room(h.need)} (${why})`}`, cell: only.expected };
    }
    case "tlaLent":
      return { reason: `TLA CPUs, held by ${h.variant % 2 ? "a container job (3f9a1c2b)" : "container jobs (3f9a1c2b, 77aa)"}`, cell: /^TLA CPUs (lent|held)\D*$/ };
    case "logs":
      return { reason: `memory (logs ${h.need} MiB of the reserve needed, 900 MiB already held of 1024 MiB)`, cell: /^log reserve full$/ };
    case "logsUnknown":
      return { reason: "memory (logs reserve unknown; saved Compose graph unavailable)", cell: /^log reserve unknown$/ };
    case "poolOrExclusive":
      return { reason: `tests pool CPUs or exclusive memory (4 GiB pool quota; ${ledgerGib(h.need)} GiB needed exclusively, ${ledgerGib(h.free)} GiB free)`, cell: /^pool or exclusive memory$/ };
    case "noDisk":
      return { reason: "disk space", cell: /^disk space$/ };
    case "memoryHold":
      return { reason: `held for 3f9a1c2b: needs ${ledgerGib(h.need)} GiB, ${ledgerGib(h.free)} free`, cell: exact(`Memory hold: ${ledgerGib(h.free)} GiB free`) };
    case "earlier":
      return { reason: "earlier queued job", cell: /^earlier queued job$/ };
    // `cpu_reservation_reason`: the head of the queue keeps room, and a later job is kept out of it.
    case "reserving":
    case "reserved": {
      const name = h.variant % 2 ? "lent" : "tests";
      const kept = h.variant % 5 ? tenth(h.free % 160) : "unknown";
      const need = 1 + (h.need % 16);
      const age = [`${1 + (h.secs % 59)}s`, "11m", "1h2m3s"][h.variant % 3]!;
      // A job id is a long hash; the cell keeps its first eight characters.
      const id = h.variant % 2 ? `3f9a1c2b${"d".repeat(56)}` : "big";
      const legacy = h.variant % 4 < 2;
      const summary = h.kind === "reserving"
        ? `reserving: ${name} pool has ${kept} of ${need} CPUs of room`
        : `held for ${id} (${legacy ? `needs ${need}, ` : ""}waiting ${age})`;
      const short = h.kind === "reserving"
        ? `Reserving: ${kept} of ${need} CPUs`
        : `Held for ${id.slice(0, 8)}: ${legacy ? `needs ${need}` : `waiting ${age}`}`;
      const rooms = `tests pool: ${room(h.free)}${h.plain ? "" : `; lent pool: ${h.tie ? "actual room unknown of 12" : room(h.need)}`}`;
      return { reason: `${summary}; ${rooms}`, cell: exact(short.replace(/(\d)\.0(?!\d)/g, "$1")) };
    }
    case "admission":
      return { reason: "admission", cell: /^admission$/ };
    case "build": {
      const [age, shown] = h.variant % 2 ? [`${h.secs} s`, `${h.secs}s`] : [`${h.secs} m 5 s`, `${h.secs}m5s`];
      return { reason: `building image (${age}${h.variant % 3 ? "" : ", no output for 2 m"})`, cell: exact(`building image: ${shown}`) };
    }
    default:
      return { reason: unknown(h), cell: exact(unknown(h).replace(/(\d)\.0(?!\d)/g, "$1")) };
  }
}

type Record_ = { waiting_for: string | null; why: string | null };

/** The record one host sends for the wait, and the cell the facts ask for (`null`: no cause to name). */
function wait(h: Facts): Record_ & { cell: RegExp | null; disk?: boolean } {
  const sentence = (...clauses: string[]) => [HEAD, ...(h.variant % 5 ? [] : [ACCOUNTING]), ...clauses, ...estimate(h)].join("; ");
  const withState = (reason: string) => (h.lentState ? `${reason}; ${STATE}` : reason);
  // What the sentence prints besides the blocker.
  const aside = () => sentence(...[[], cpuClauses(h, "general"), memoryClauses(h), [...cpuClauses(h, "counted"), ...memoryClauses(h)]][(h.variant >> 2) % 4]!);
  switch (h.kind) {
    case "general":
    case "tla":
    case "counted":
    case "measured": {
      const reason = h.kind === "tla" ? "CPUs" : `the tests pool (12 of 16 CPUs ${h.kind === "general" ? "admitted" : "counted"})`;
      const { need, free } = cpuFacts(h);
      return { waiting_for: h.kind === "general" && h.variant % 3 === 0 ? "general CPUs" : reason, why: sentence(...cpuClauses(h, h.kind)), cell: exact(`${free} CPUs free, need ${need}`) };
    }
    case "memory":
    case "margin":
    case "lentMemory":
    case "lentMargin":
    case "nullReason": {
      const need = marginForm(h.kind) ? `${ledgerGib(h.need)}+${ledgerGib(h.margin)}` : ledgerGib(h.need);
      const cell = splitMemory(h)
        ? exact(`${size(mibs(h).free)} free, need ${size(mibs(h).need)}${marginForm(h.kind) ? `+${size(mibs(h).margin)}` : ""}`)
        : exact(`${ledgerGib(h.free)} GiB free, need ${need}`);
      if (splitMemory(h)) return { waiting_for: memoryReason(h), why: sentence(memoryReason(h)), cell };
      // A lent-pool host writes one blocker clause behind both pools' load.
      if (h.kind === "lentMemory" || h.kind === "lentMargin") return { waiting_for: `${memoryReason(h)}; ${STATE}`, why: [HEAD, ACCOUNTING, STATE, memoryReason(h)].join("; "), cell };
      const cpuToo = h.variant % 3 === 0 ? cpuClauses(h, "general") : [];
      const reason = h.kind === "nullReason" ? null : h.variant % 7 === 0 && h.kind === "memory" ? "memory" : memoryReason(h);
      return { waiting_for: reason, why: sentence(...cpuToo, ...memoryClauses(h)), cell };
    }
    case "disk":
      return { waiting_for: withState("disk space"), why: aside(), cell: null, disk: true };
    case "noHost": {
      const reason = unknown(h);
      return { waiting_for: reason, why: h.variant % 2 ? `no host can run it: host: ${reason}; mac: runner unavailable` : null, cell: blocker(h).cell };
    }
    case "words": {
      // A service wait is its own sentence; a ledger note sits beside the numbers; a pool host may send no sentence.
      const { reason, cell } = blocker(h);
      return { waiting_for: reason, why: [reason, null, aside()][h.variant % 3]!, cell };
    }
    case "bare": {
      // A resource named with no figure of what is free.
      const forms: ReadonlyArray<[string | null, string | null, string | null]> = [
        ["CPUs", null, "for CPUs"],
        ["general CPUs", null, "for general CPUs"],
        ["memory", sentence(), "for memory"],
        ["CPUs", [HEAD, `needs 8 CPUs`, "— no cap"].join("; "), "needs 8 CPUs"],
        ["memory (1 GiB needed)", "memory (1 GiB needed)", "memory (1 GiB needed)"],
        ["the tests pool (12 of 16 CPUs admitted)", null, "the tests pool (12 of 16 CPUs admitted)"],
        [null, sentence(), null],
        // A sentence that does not say the resource.
        ["CPUs", HEAD, "for CPUs"],
        ["general CPUs", HEAD, "for general CPUs"],
        // A need with nothing free to set it against.
        ["memory", [HEAD, "needs 8.0 GiB", "— no cap"].join("; "), "needs 8 GiB"],
      ];
      const [waiting_for, why, cell] = forms[h.variant % forms.length]!;
      return { waiting_for, why, cell: cell === null ? null : exact(cell) };
    }
    default: {
      const { reason, cell } = blocker(h);
      const waiting_for = h.kind === "build" ? reason : withState(reason);
      return { waiting_for, why: h.kind === "build" ? reason : aside(), cell };
    }
  }
}

// ---- The page around the record ----

const GIB = 2 ** 30;
/** Two filesystems; the one with less free space over its floor is the one to show. A zero floor never holds admission. */
function disks(h: Facts) {
  const one = { filesystem: "/data", free_bytes: (h.free / 10) * GIB, total_bytes: 590 * GIB, floor_bytes: 300 * GIB, short: h.free < 3000 };
  const other = { filesystem: "/var", free_bytes: 500 * GIB, total_bytes: 590 * GIB, floor_bytes: h.variant % 2 ? GIB : 0, short: false };
  const list = h.variant % 3 ? [one, other] : [other, one];
  return { list, figures: `${(h.free / 10).toFixed(1)} GiB free of 590 GiB · floor 300 GiB${one.short ? " · short" : ""}`, free: ledgerGib(h.free) };
}

const SINCE = "queue held since 20:51:44";
const LONG_HOLD = "a reason too long for the cell";

function plan(h: Facts) {
  // A hold can also cover a job that no host lists, with or without an image build.
  const unlisted = h.kind === "nothing" || h.kind === "buildOnly";
  const held = h.kind === "heldJob" || (unlisted && h.variant % 3 === 1);
  const queueHeld = h.kind === "heldQueue" || (unlisted && h.variant % 3 === 2);
  const record: Record_ | undefined =
    unlisted
      ? undefined
      : h.kind === "queueHold"
        ? { waiting_for: "queue held", why: h.variant % 3 === 0 ? null : `${SINCE} (deploy); needs 2 CPUs declared; 0.0 free of 8 in pool` }
        : held || queueHeld
          ? [
              { waiting_for: "hold", why: HEAD },
              { waiting_for: "CPUs", why: [HEAD, ...cpuClauses(h, "general")].join("; ") },
              { waiting_for: "general CPUs", why: null },
              { waiting_for: "queue held", why: `${SINCE}` },
              { waiting_for: null, why: HEAD },
            ][h.variant % 5]!
          : wait(h);
  const diskWait = h.kind === "disk";
  const figures = diskWait ? disks(h) : undefined;
  // A host reports its disks whatever the job waits for.
  const report = figures ?? (h.tie && h.kind !== "noDisk" ? disks(h) : undefined);
  const sent = (r: Record_) =>({ id: "j", waiting_for: r.waiting_for, why: r.why, short: h.sendsShort && r.why ? apiShort(r.why) : null });
  const other: Record_ = { waiting_for: "pinned to host", why: null };
  const silent = { id: "j", waiting_for: null, why: null, short: null };
  const hosts = record && [
    // A host that says nothing about the job comes first: the next one's reason is the job's.
    ...(h.second === "blank" ? [{ host: "arm", waiting: [silent, { ...sent(other), id: "else" }] }] : []),
    { host: "host", disk: report?.list, waiting: [sent(record)] },
    ...(h.second === "other" ? [{ host: "mac", waiting: [sent(other)] }] : []),
  ];
  const hold = held ? ["", "the fix", LONG_HOLD][h.variant % 3]! : null;
  return {
    h,
    record,
    figures,
    hosts,
    job: {
      id: "j",
      state: held ? ("held" as const) : ("queued" as const),
      hold: hold || null,
      build_waiting: h.kind === "buildOnly" ? "building image (7 s)" : undefined,
    },
    queueHeld,
  };
}

/** The short cause the facts ask for. A disk's free figure comes from the host's report. */
function expectedCell(p: ReturnType<typeof plan>): RegExp | string | null | undefined {
  if (!(HOLDS as ReadonlyArray<Kind>).includes(p.h.kind)) return p.figures ? exact(`Disk: ${p.figures.free} GiB free`) : wait(p.h).cell;
  if (p.job.state === "held") return p.job.hold ? `held: ${p.job.hold}` : "held";
  if (p.queueHeld || p.h.kind === "queueHold") return p.record?.why?.startsWith(SINCE) ? SINCE : "queue held";
  return p.job.build_waiting ? "building image: 7s" : undefined;
}

/** Each host's full sentence, led by its reason when the sentence does not say it; a hold leads everything. */
function expectedDetail(p: ReturnType<typeof plan>): string | undefined {
  const full = (p.hosts ?? []).flatMap((host) => {
    const sent = host.waiting[0]!;
    const text = sent.why || sent.waiting_for;
    if (!text) return [];
    const reason = sent.waiting_for;
    const leads = reason && !["hold", "cpus", "general cpus", "memory"].includes(reason.toLowerCase()) && !text.toLowerCase().includes(reason.toLowerCase());
    const where = p.hosts!.length > 1 ? ` on ${host.host}` : "";
    const figures = host.host === "host" && p.figures ? ` (${p.figures.figures})` : "";
    return [{ text: `${leads ? `${reason}; ` : ""}${text}${where}${figures}`, detailed: Boolean(sent.why) }];
  });
  const joined = p.job.build_waiting ?? (full.length ? full.map((x) => x.text).join("; ") : undefined);
  const detailed = Boolean(p.job.build_waiting) || full.some((x) => x.detailed);
  const ownHold = p.job.state === "held" ? (p.job.hold ? `held: ${p.job.hold}` : "held") : undefined;
  const queueHold = p.queueHeld && !p.record?.why?.startsWith("queue held") && p.record?.waiting_for !== "queue held" ? "queue held" : undefined;
  const hold = ownHold ?? queueHold;
  return hold ? `${hold}${detailed ? `; ${joined}` : ""}` : joined;
}

function check(h: Facts) {
  const p = plan(h);
  const { reason, title } = queueCell(p.job, p.hosts as unknown as Parameters<typeof queueCell>[1], p.queueHeld);
  const cell = expectedCell(p);
  if (cell instanceof RegExp) expect(reason ?? "").toMatch(cell);
  else expect(reason || undefined).toBe(cell ?? undefined);
  expect(reason ?? "").not.toMatch(/Wait details|#\d+ of|\d\.0(?!\d)/);
  expect(title).toBe(expectedDetail(p));
}

// A pool with more CPUs declared than it has: its free count is 0, never negative.
const OVERDECLARED: Facts = { kind: "onePool", need: 40, free: 20, margin: 1, secs: 1, variant: 1, word: "a", sendsShort: false, lentState: false, obstacle: 6, plain: true, tie: false, second: "none" };

test.each(ALL)("queue cell: %s", (kind) => {
  fc.assert(fc.property(facts(kind), check), { seed: 1, numRuns: 150, examples: kind === OVERDECLARED.kind ? [[OVERDECLARED]] : [] });
});
