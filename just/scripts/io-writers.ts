#!/usr/bin/env node
// Sample Linux process writes; run on the host as a user able to read /proc.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const CONTAINER = /(?:^|[/\-])([0-9a-f]{64})(?:\.scope|\/|$)/m;

export type SampleEntry = [start: string, writeBytes: number, command: string, container: string | null];
export type RateRow = [job: string, command: string, pid: string, mbPerSec: number];

export function sample(proc: string): Map<string, SampleEntry> {
  const result = new Map<string, SampleEntry>();
  let denied = 0;
  // Dirent lookup can lstat an exited PID before the per-process error handler runs.
  for (const pid of fs.readdirSync(proc)) {
    if (!/^\d+$/.test(pid)) continue;
    const dir = path.join(proc, pid);
    try {
      const statRaw = fs.readFileSync(path.join(dir, "stat"), "utf8");
      const paren = statRaw.lastIndexOf(")");
      if (paren < 0) continue;
      const stat = statRaw.slice(paren + 1).trim().split(/\s+/);
      const ioLines = fs.readFileSync(path.join(dir, "io"), "utf8").split(/\r?\n/);
      const io: Record<string, string> = {};
      for (const line of ioLines) {
        const idx = line.indexOf(":");
        if (idx >= 0) io[line.slice(0, idx)] = line.slice(idx + 1).trim();
      }
      if (!stat[19] || io.write_bytes === undefined) continue;
      const writeBytes = Number.parseInt(io.write_bytes, 10);
      if (Number.isNaN(writeBytes)) continue;
      const cgroup = fs.readFileSync(path.join(dir, "cgroup"), "utf8");
      const match = CONTAINER.exec(cgroup);
      const comm = fs.readFileSync(path.join(dir, "comm"), "utf8").trim();
      result.set(pid, [stat[19], writeBytes, comm, match ? match[1] : null]);
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code;
      if (code === "EACCES" || code === "EPERM") {
        denied += 1;
      }
    }
  }
  if (denied > 0) {
    console.error(`warning: ${denied} processes inaccessible in ${proc}`);
  }
  return result;
}

export function rates(
  first: Map<string, SampleEntry>,
  second: Map<string, SampleEntry>,
  jobs: Record<string, string>,
  seconds: number,
): RateRow[] {
  const rows: RateRow[] = [];
  for (const [pid, [start, count, command, container]] of second.entries()) {
    const old = first.get(pid);
    if (old && old[0] === start && old[3] === container && count > old[1]) {
      const job = (container && jobs[container]) || container || "(host)";
      rows.push([job, command, pid, (count - old[1]) / seconds / 1_000_000]);
    }
  }
  return rows.sort((a, b) => {
    if (a[0] !== b[0]) return a[0] < b[0] ? -1 : 1;
    if (a[1] !== b[1]) return a[1] < b[1] ? -1 : 1;
    if (a[3] !== b[3]) return b[3] - a[3];
    return a[2] < b[2] ? -1 : a[2] > b[2] ? 1 : 0;
  });
}

function jobsByContainer(): Record<string, string> {
  const ids = execFileSync("podman", ["ps", "-q", "--no-trunc"], { encoding: "utf8" })
    .trim()
    .split(/\s+/)
    .filter(Boolean);
  if (ids.length === 0) return {};
  const containers = JSON.parse(execFileSync("podman", ["inspect", ...ids], { encoding: "utf8" })) as Array<{
    Id: string;
    Config?: { Labels?: Record<string, string> };
  }>;
  const map: Record<string, string> = {};
  for (const c of containers) {
    map[c.Id] = c.Config?.Labels?.["wrq.job"] || c.Id;
  }
  return map;
}

async function main(): Promise<number> {
  let jobs: Record<string, string>;
  let first: Map<string, SampleEntry>;
  let second: Map<string, SampleEntry>;
  let elapsed: number;
  try {
    jobs = jobsByContainer();
    first = sample("/proc");
    const start = process.hrtime.bigint();
    await new Promise((resolve) => setTimeout(resolve, 20_000));
    second = sample("/proc");
    elapsed = Number(process.hrtime.bigint() - start) / 1e9;
  } catch (error) {
    console.error(`io-writers: ${(error as Error).message || error}`);
    return 1;
  }
  console.log(
    "WARNING: non-additive inclusive rates include waited-for children; " +
      "rates cannot attribute writes to a parent or identify paths. " +
      "Use /proc/<pid>/fd or lsof for path evidence.",
  );
  console.log(`job / container\tcommand\tPID\tMB/s (${elapsed.toFixed(1)} s)`);
  for (const [job, command, pid, rate] of rates(first, second, jobs, elapsed)) {
    console.log(`${job}\t${command}\t${pid}\t${rate.toFixed(3)}`);
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(await main());
}
