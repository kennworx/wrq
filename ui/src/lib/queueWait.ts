import type { Host, Job, SnapshotOrder } from "../api/api";
import { diskFigures, worstDisk } from "./disk";
import { gibText } from "./format";
import { waitingCause } from "./waiting";

// The ledger prints pool accounting even when the job is not waiting for the pool.
const POOL = /\b(tests|lent) pool: (?!\d+ CPUs declared, \d+ overbooked\b)(.*?)(?=; (?:tests|lent) pool: |$)/g;
/** A `waiting_for` whose figures, if the sentence has them, are the cause. */
const RESOURCE = /^(?:CPUs|general CPUs|the tests pool \(|memory(?: \((?!logs)|$))/;
const CPU_HOLD = /^held for (\S+) \((needs \d+|waiting [\dhms]+)[,)]/;
/** Clauses that name no blocker: the queue position, pool accounting and estimates. */
const NOT_A_BLOCKER = /^(?:#\d|tests pool: \d+ CPUs declared|— |the first |expected start )/;

/** The blocker's own words: the first clause that names one, split outside parentheses. */
const words = (text: string) => text.split(/;(?![^()]*\))/).map((clause) => clause.trim()).find((clause) => !NOT_A_BLOCKER.test(clause));

const mib = (n: string) => gibText(Number(n) / 1024);

function memoryFigures(full: string): string | undefined {
  // A job with a tmpfs reserve is written in MiB, its need with the declared split.
  const split = /\bmemory \((\d+) MiB(?: \(\d+ MiB \+ \d+ MiB tmpfs\))? (?:needed|counted plus (\d+) MiB overrun margin), (\d+) MiB free of \d+ MiB\)/.exec(full);
  if (split) return `${mib(split[3]!)} free, need ${mib(split[1]!)}${split[2] ? `+${mib(split[2])}` : ""}`;
  // A lent-pool host writes one blocker clause; any other writes the need and the free amount apart.
  const clause = /\bmemory \(([\d.]+) GiB (?:needed|counted plus ([\d.]+) GiB overrun margin), ([\d.]+) GiB free\)/.exec(full);
  const need = /\bneeds ([\d.]+) GiB(?: [^;]*?plus ([\d.]+) GiB overrun margin)?/.exec(full);
  const [, needed, margin, free] = clause ?? [undefined, need?.[1], need?.[2], /\b([\d.]+) GiB free of /.exec(full)?.[1]];
  return needed && free ? `${free} GiB free, need ${needed}${margin ? `+${margin}` : ""}` : undefined;
}

/** The roomier of the pools that can take the job, with its obstacle or its room. */
function poolFigures(full: string): string | undefined {
  const pools = [...full.matchAll(POOL)].map(([, name, detail]) => ({
    name: name === "tests" ? "Tests" : "Lent",
    detail: detail!,
    room: /actual room ([\d.]+) of /.exec(detail!)?.[1],
  }));
  const eligible = pools.filter(({ detail }) => !/CI lending disabled|CPU kind not eligible/.test(detail));
  const pool = eligible.reduce<(typeof pools)[number] | undefined>((best, next) => (
    !best || Number(next.room ?? -1) > Number(best.room ?? -1) ? next : best
  ), undefined);
  if (!pool) return undefined;
  const { name, detail, room } = pool;
  const brake = /admission brake holding at ([\d.]+%)/.exec(detail);
  if (brake) return `${name} brake: ${brake[1]} load`;
  const ramp = /ramping: .*?, (\d+) s of \d+ s left/.exec(detail);
  if (ramp) return `${name} ramp: ${ramp[1]}s left`;
  const load = /pool load ([\d.]+%)/.exec(detail);
  if (load) return `${name} pool: ${load[1]} load`;
  const capacity = /needs ([\d.]+) CPUs, ([\d.]+) available/.exec(detail);
  if (capacity) return `${name}: needs ${capacity[1]}, has ${capacity[2]}`;
  const settling = /settling \((\d+) s\)/.exec(detail);
  if (settling) return `${name} settling: ${settling[1]}s left`;
  if (/start confirmation/.test(detail)) return `${name}: start confirmation`;
  const frozen = /job frozen (by load|on overload)/.exec(detail);
  if (frozen) return `${name}: frozen ${frozen[1]}`;
  if (/pool saturated/.test(detail)) return `${name}: saturated`;
  if (/counted CPU demand exceeds/.test(detail)) return `${name}: counted demand full`;
  // A host that does not overbook by load states the need and what is declared.
  const declared = /^needs (\d+) CPUs \((\d+) of (\d+) CPUs declared\)/.exec(detail);
  if (declared) return `${name}: needs ${declared[1]}, has ${Math.max(0, Number(declared[3]) - Number(declared[2]))}`;
  return room === undefined ? `${name} pool` : `${name} pool: ${room} CPUs free`;
}

/** Condense one blocker, as `text` and the `full` sentence that carries its figures. */
function shortWait(text: string, full = text): string | undefined {
  const queueHold = /^queue held(?: since \d{2}:\d{2}:\d{2})?\b/.exec(text);
  if (queueHold) return queueHold[0];
  const reservation = /^held for .+?: needs [\d.]+ GiB, ([\d.]+) free\b/.exec(text);
  if (reservation) return `Memory hold: ${reservation[1]} GiB free`;
  // A CPU reservation lists both pools' room after itself; the reservation is the cause.
  const reserving = /^reserving: (?:tests|lent) pool has (\S+) of (\d+) CPUs/.exec(text);
  if (reserving) return `Reserving: ${reserving[1]} of ${reserving[2]} CPUs`;
  const heldFor = CPU_HOLD.exec(text);
  if (heldFor) return `Held for ${heldFor[1]!.slice(0, 8)}: ${heldFor[2]}`;
  // Blockers the ledger names without a free figure of their own, or whose figures are not the cause.
  if (/^TLA CPUs, held by /.test(text)) return "TLA CPUs lent out";
  const logs = /^memory \(logs (reserve unknown)?/.exec(text);
  if (logs) return logs[1] ? "log reserve unknown" : "log reserve full";
  if (/^tests pool CPUs or exclusive memory\b/.test(text)) return "pool or exclusive memory";
  const figures = memoryFigures(full) ?? poolFigures(full);
  if (figures) return figures;
  const build = /^(building image) \(([^,)]+)/.exec(text);
  if (build) return `${build[1]}: ${build[2]!.replaceAll(" ", "")}`;
  const settling = /^settling \((\d+) s\)/.exec(text);
  if (settling) return `settling: ${settling[1]}s left`;
  const load = /^(?:lent )?pool load ([\d.]+%)/.exec(text);
  if (load) return `pool load ${load[1]}`;
  const need = /\bneeds ([\d.]+) (?:TLA )?CPUs?\b/.exec(text);
  const free = /\b([\d.]+) free of \d+ (?:general|TLA|in pool)\b/.exec(full);
  if (need && free) return `${free[1]} CPUs free, need ${need[1]}`;
  return words(text);
}

type Record_ = Host["waiting"][number];

type JobStates = ReadonlyMap<string, Pick<Job, "state" | "snapshot">>;

/** Suppress a host wait only when a newer publication contradicts its holder's state. */
export function currentHostWait(record: Record_, host: SnapshotOrder | undefined, jobs?: JobStates): Record_ {
  const holder = CPU_HOLD.exec(record.waiting_for ?? "")?.[1];
  const job = holder ? jobs?.get(holder) : undefined;
  if (!host || !job?.snapshot || job.snapshot.epoch !== host.epoch || job.snapshot.seq <= host.seq) return record;
  return job.state !== "queued" ? { id: record.id, waiting_for: null } : record;
}

/** One host's cause. The sentence prints CPU and memory figures whatever the job waits for, so `waiting_for` decides. */
function cause({ waiting_for, short, why }: Record_, disk: ReturnType<typeof worstDisk>): string | undefined {
  if (why?.startsWith("queue held")) return shortWait(why);
  if (disk) return `Disk: ${(disk.free_bytes / 2 ** 30).toFixed(1)} GiB free`;
  if (waiting_for && !RESOURCE.test(waiting_for)) return shortWait(waiting_for);
  const text = short || why || waiting_for!;
  return shortWait(text, why || text) ?? waiting_for ?? undefined;
}

type Waiting = { short: string | undefined; full: string; detailed: boolean };

/**
 * What a waiting job waits for, from the hosts' ledgers: every host lists every waiting job with its own reason (none where it has
 * none). The cell shows the first reason, the detail all of them, with host names when there are several.
 */
function hostsWait(id: string, hosts: Host[] | undefined, jobs?: JobStates): Waiting | undefined {
  const all: Waiting[] = [];
  for (const host of hosts ?? []) {
    for (const wait of host.waiting) {
      if (wait.id !== id) continue;
      const record = currentHostWait(wait, host.snapshot, jobs);
      const { waiting_for, short, why } = record;
      const text = why || waiting_for;
      if (!text) continue;
      const suffix = hosts!.length > 1 ? ` on ${host.host}` : "";
      const disk = waiting_for?.startsWith("disk space") ? worstDisk(host.disk ?? []) : undefined;
      const figures = disk ? ` (${diskFigures(disk)})` : "";
      const full = `${waitingCause(waiting_for === "hold" ? null : waiting_for, text)}${suffix}${figures}`;
      all.push({ short: cause(record, disk), full, detailed: Boolean(short || why) });
    }
  }
  return all[0] && { short: all[0].short, full: all.map((x) => x.full).join("; "), detailed: all.some((x) => x.detailed) };
}

/** A resource named alone reads `for memory`; figures drop a trailing `.0`. */
const shown = (reason: string) =>
  reason === "memory" || reason === "CPUs" || reason === "general CPUs" ? `for ${reason}` : reason.replace(/(\d)\.0(?!\d)/g, "$1");

/** The Expected cell of one queued or held job: the short cause, and the detail that opens from it. */
export function queueCell(job: Pick<Job, "id" | "state" | "hold" | "build_waiting">, hosts: Host[] | undefined, queueHeld?: boolean, jobs?: JobStates): { reason: string | undefined; title: string | undefined } {
  const build = job.build_waiting;
  const waits = hostsWait(job.id, hosts, jobs) ?? (build ? { short: shortWait(build), full: build, detailed: true } : undefined);
  const held = job.state === "held" ? (job.hold ? `held: ${job.hold}` : "held") : undefined;
  const prefix = held || (queueHeld && !waits?.short?.startsWith("queue held") ? "queue held" : undefined);
  if (!prefix) return { reason: waits?.short && shown(waits.short), title: waits?.full };
  return { reason: prefix, title: `${prefix}${waits?.detailed ? `; ${waits.full}` : ""}` };
}
