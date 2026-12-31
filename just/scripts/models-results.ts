#!/usr/bin/env node
// Record queue verdicts, or check the committed results without a queue.
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HEADER = "| Configuration | Outcome | Distinct states | Generated | Depth | Time | Job |\n";
const RULE = "| --- | --- | --- | --- | --- | --- | --- |\n";
const STAMP = "<!-- models-results sha256: ";
const UNREACHED = "inv_unreached_";
// Match the CLI's Quint token scan; `from` is reserved for file imports.
const QUINT_TOKENS = /\/\/[^\r\n]*|\/\*[\s\S]*?\*\/|"[^"]*"|[a-zA-Z_][a-zA-Z_0-9]*|\S/g;

export type TomlValue = string | number | boolean | TomlValue[] | { [key: string]: TomlValue };
export type JobRecord = Record<string, TomlValue>;
export type ConfigEntry = [name: string, cfg: string | null, job: JobRecord];
export type PackageHashes = [specHash: string, configHash: string];

function sha256Hex(data: Buffer | string): string {
  return createHash("sha256").update(data).digest("hex");
}

function stripComment(line: string): string {
  let quote: string | null = null;
  let escape = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (quote) {
      if (escape) {
        escape = false;
      } else if (quote === '"' && ch === "\\") {
        escape = true;
      } else if (ch === quote) {
        quote = null;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === "#") {
      return line.slice(0, i);
    }
  }
  return line;
}

function splitTopLevel(text: string, sep: string): string[] {
  const parts: string[] = [];
  let quote: string | null = null;
  let escape = false;
  let depth = 0;
  let start = 0;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (quote) {
      if (escape) {
        escape = false;
      } else if (quote === '"' && ch === "\\") {
        escape = true;
      } else if (ch === quote) {
        quote = null;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === "[" || ch === "{") {
      depth += 1;
    } else if (ch === "]" || ch === "}") {
      depth -= 1;
    } else if (ch === sep && depth === 0) {
      parts.push(text.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(text.slice(start));
  return parts;
}

function parseTomlValue(raw: string): TomlValue {
  const s = raw.trim();
  if (s.startsWith('"')) return JSON.parse(s) as string;
  if (s.startsWith("'")) return s.slice(1, -1);
  if (s === "true") return true;
  if (s === "false") return false;
  if (/^-?\d+$/.test(s)) return Number.parseInt(s, 10);
  if (s.startsWith("[") && s.endsWith("]")) {
    const inner = s.slice(1, -1).trim();
    if (!inner) return [];
    return splitTopLevel(inner, ",")
      .map((part) => part.trim())
      .filter(Boolean)
      .map(parseTomlValue);
  }
  if (s.startsWith("{") && s.endsWith("}")) {
    const inner = s.slice(1, -1).trim();
    const obj: Record<string, TomlValue> = {};
    if (!inner) return obj;
    for (const part of splitTopLevel(inner, ",")) {
      const trimmed = part.trim();
      if (!trimmed) continue;
      const eq = trimmed.indexOf("=");
      if (eq < 0) throw new Error(`invalid inline table entry: ${trimmed}`);
      const key = trimmed.slice(0, eq).trim().replace(/^["']|["']$/g, "");
      obj[key] = parseTomlValue(trimmed.slice(eq + 1));
    }
    return obj;
  }
  throw new Error(`unsupported TOML value: ${s}`);
}

export function parseTomlJobs(text: string): Record<string, JobRecord> {
  const jobs: Record<string, JobRecord> = {};
  let current: JobRecord | null = null;
  for (const rawLine of text.split(/\r?\n/)) {
    const line = stripComment(rawLine).trim();
    if (!line) continue;
    const header = /^\[([^\]]+)\]$/.exec(line);
    if (header) {
      const section = header[1].trim();
      if (section.startsWith("jobs.")) {
        const name = section.slice("jobs.".length).replace(/^["']|["']$/g, "");
        current = {};
        jobs[name] = current;
      } else {
        current = null;
      }
      continue;
    }
    if (!current) continue;
    const eq = line.indexOf("=");
    if (eq < 0) continue;
    const key = line.slice(0, eq).trim();
    current[key] = parseTomlValue(line.slice(eq + 1));
  }
  return jobs;
}

class PyTuple {
  items: unknown[];
  constructor(items: unknown[]) {
    this.items = items;
  }
}

function pyReprString(str: string): string {
  const hasSingle = str.includes("'");
  const hasDouble = str.includes('"');
  const quote = hasSingle && !hasDouble ? '"' : "'";
  let out = quote;
  for (const ch of str) {
    if (ch === "\\") out += "\\\\";
    else if (ch === quote) out += `\\${quote}`;
    else if (ch === "\n") out += "\\n";
    else if (ch === "\r") out += "\\r";
    else if (ch === "\t") out += "\\t";
    else out += ch;
  }
  return out + quote;
}

function pyRepr(val: unknown): string {
  if (val === null || val === undefined) return "None";
  if (typeof val === "boolean") return val ? "True" : "False";
  if (typeof val === "number") return String(val);
  if (typeof val === "string") return pyReprString(val);
  if (val instanceof PyTuple) {
    const inner = val.items.map(pyRepr).join(", ");
    return val.items.length === 1 ? `(${inner},)` : `(${inner})`;
  }
  if (Array.isArray(val)) {
    return `[${val.map(pyRepr).join(", ")}]`;
  }
  const entries = Object.entries(val as Record<string, unknown>).map(
    ([k, v]) => `${pyReprString(k)}: ${pyRepr(v)}`,
  );
  return `{${entries.join(", ")}}`;
}

function globSimple(baseDir: string, pattern: string): string[] {
  if (!fs.existsSync(baseDir)) return [];
  const results: string[] = [];
  const parts = pattern.split("/");
  function walk(dir: string, idx: number, rel: string): void {
    if (!fs.existsSync(dir)) return;
    const entries = fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1));
    const pat = parts[idx];
    const re = new RegExp(`^${pat.replace(/[.+^${}()|[\]\\]/g, "\\$&").replace(/\*/g, "[^/]*")}$`);
    for (const entry of entries) {
      if (!re.test(entry.name)) continue;
      const nextRel = rel ? `${rel}/${entry.name}` : entry.name;
      const nextDir = path.join(dir, entry.name);
      if (idx === parts.length - 1) {
        results.push(nextRel);
      } else if (entry.isDirectory()) {
        walk(nextDir, idx + 1, nextRel);
      }
    }
  }
  walk(baseDir, 0, baseDir);
  return results.sort();
}

export function jobFiles(): string[] {
  const files: string[] = [];
  if (fs.existsSync(".wrq.toml") && fs.statSync(".wrq.toml").isFile()) {
    files.push(".wrq.toml");
  }
  files.push(...globSimple("models", "*/.wrq.toml"));
  files.push(...globSimple("models", "*/tla/.wrq.toml"));
  return files;
}

function jobFileFor(name: string): string {
  for (const file of jobFiles()) {
    const jobs = parseTomlJobs(fs.readFileSync(file, "utf8"));
    if (Object.hasOwn(jobs, name)) return file;
  }
  return ".wrq.toml";
}

function isRelativeTo(p: string, base: string): boolean {
  return p === base || p.startsWith(`${base}/`);
}

export function discover(): Map<string, ConfigEntry[]> {
  const groups = new Map<string, ConfigEntry[]>();
  for (const p of globSimple("models", "*/*.qnt")) {
    groups.set(path.posix.dirname(p), []);
  }
  for (const pattern of ["*/*.tla", "*/tla/*.tla"]) {
    for (const p of globSimple("models", pattern)) {
      groups.set(path.posix.dirname(p), []);
    }
  }
  for (const file of jobFiles()) {
    const base = path.posix.dirname(file);
    const jobs = parseTomlJobs(fs.readFileSync(file, "utf8"));
    for (const [name, rawJob] of Object.entries(jobs).sort((a, b) => (a[0] < b[0] ? -1 : 1))) {
      if (rawJob.kind === "quint") {
        const modelVal = String(rawJob.model);
        const resolved = path.posix.normalize(base === "." ? modelVal : path.posix.join(base, modelVal));
        const job: JobRecord = { ...rawJob, model: resolved };
        const group = path.posix.dirname(resolved);
        if (isRelativeTo(group, "models")) {
          if (!groups.has(group)) groups.set(group, []);
          groups.get(group)!.push([name, null, job]);
        }
      }
      if (rawJob.kind === "tla") {
        const dirVal = String(rawJob.model_dir || ".");
        const resolved = path.posix.normalize(base === "." ? dirVal : path.posix.join(base, dirVal));
        const job: JobRecord = { ...rawJob, model_dir: resolved };
        const group = resolved;
        if (isRelativeTo(group, "models")) {
          if (!groups.has(group)) groups.set(group, []);
          for (const entry of (job.cfgs as TomlValue[] | undefined) || []) {
            const cfg = typeof entry === "string" ? entry : String((entry as Record<string, TomlValue>).name);
            groups.get(group)!.push([name, cfg, job]);
          }
        }
      }
    }
  }
  for (const configs of groups.values()) {
    configs.sort((a, b) => {
      if (a[0] !== b[0]) return a[0] < b[0] ? -1 : 1;
      const ca = a[1] || "";
      const cb = b[1] || "";
      return ca < cb ? -1 : ca > cb ? 1 : 0;
    });
  }
  return new Map([...groups.entries()].sort((a, b) => (a[0] < b[0] ? -1 : 1)));
}

function label(name: string, cfg: string | null): string {
  return cfg || name;
}

function command(bin: string, args: string[], opts: { timeout?: number } = {}): string {
  return execFileSync(bin, args, {
    encoding: "utf8",
    stdio: ["pipe", "pipe", "pipe"],
    ...opts,
  });
}

function quintFiles(): Set<string> {
  if (fs.existsSync(".git")) {
    const out = command("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.qnt"]);
    return new Set(out.split("\0").filter(Boolean));
  }
  const found = new Set<string>();
  function walk(dir: string, rel: string): void {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const nextRel = rel ? `${rel}/${entry.name}` : entry.name;
      const top = nextRel.split("/")[0];
      if (top === "tmp" || top === "target") continue;
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) walk(full, nextRel);
      else if (entry.name.endsWith(".qnt")) found.add(nextRel);
    }
  }
  walk(".", "");
  return found;
}

function hasSymlinkComponent(relPath: string): boolean {
  const parts = relPath.split("/");
  let cur = "";
  for (const part of parts) {
    cur = cur ? `${cur}/${part}` : part;
    try {
      if (fs.lstatSync(cur).isSymbolicLink()) return true;
    } catch {
      return false;
    }
  }
  return false;
}

function quintSources(model: string): Map<string, Buffer> {
  const inventory = new Set(
    [...quintFiles()].filter((p) => {
      try {
        fs.lstatSync(p);
        return true;
      } catch {
        return false;
      }
    }),
  );
  const modelDir = path.posix.dirname(model);
  const pending = [model, ...[...inventory].sort().filter((p) => isRelativeTo(p, modelDir))];
  const files = new Map<string, Buffer>();
  while (pending.length > 0) {
    const p = pending.pop()!;
    const name = `model/${p}`;
    if (files.has(name)) continue;
    if (!fs.existsSync(p) || !fs.statSync(p).isFile() || hasSymlinkComponent(p)) {
      throw new Error(`Quint source ${p} must be a regular file without symlinks`);
    }
    const parts = p.split("/");
    if (parts.some((seg) => !/^[a-zA-Z_0-9.-]+$/.test(seg) || seg === "..")) {
      throw new Error(`invalid Quint source path ${p}`);
    }
    const data = fs.readFileSync(p);
    files.set(name, data);
    let afterFrom = false;
    const text = data.toString("utf8");
    for (const match of text.matchAll(QUINT_TOKENS)) {
      const token = match[0];
      if (token.startsWith("//") || token.startsWith("/*")) continue;
      if (afterFrom && token.startsWith('"')) {
        const stem = token.slice(1, -1);
        const target = path.posix.normalize(path.posix.join(path.posix.dirname(p), `${stem}.qnt`));
        if (stem.startsWith("/") || target.split("/")[0] === "..") {
          throw new Error(`invalid import '${stem}' in ${p}`);
        }
        if (target !== model && !inventory.has(target)) {
          throw new Error(`undeclared import ${target} in ${p} (missing or Git-ignored)`);
        }
        pending.push(target);
      }
      afterFrom = token === "from";
    }
  }
  return files;
}

export function packageModel(group: string, cfg: string | null, job: JobRecord): PackageHashes {
  let options = [...new Set(((job.tlc_opts as string[] | undefined) || []))].sort();
  let settings: Buffer = Buffer.alloc(0);
  let files: Map<string, Buffer>;
  if (cfg) {
    const extendsDirs = (job.extends as string[] | undefined) || [];
    const dirs: Array<[string, string]> = [
      ["model", group],
      ...extendsDirs.map((d, i): [string, string] => [`lib/${i}`, path.posix.join(group, d)]),
    ];
    const entries = new Map<string, string>();
    for (const [prefix, d] of dirs) {
      if (!fs.existsSync(d)) continue;
      for (const name of fs.readdirSync(d)) {
        if (!name.endsWith(".tla") || name.startsWith(".") || name.includes("_TTrace_")) continue;
        entries.set(`${prefix}/${name}`, path.posix.join(d, name));
      }
    }
    for (const p of entries.values()) {
      if (!fs.existsSync(p) || !fs.statSync(p).isFile() || hasSymlinkComponent(p)) {
        throw new Error("packaged model sources must be regular files without symlinks");
      }
    }
    files = new Map([...entries.entries()].map(([name, p]) => [name, fs.readFileSync(p)]));
    settings = fs.readFileSync(path.posix.join(group, cfg));
  } else {
    const model = String(job.model);
    files = quintSources(model);
    const checking: Array<[string, string]> = [];
    for (const key of ["init", "step", "temporal", "constraint", "must_fail"]) {
      if (Object.hasOwn(job, key)) checking.push([key, String(job[key])]);
    }
    for (const val of (job.invariants as string[] | undefined) || []) {
      checking.push(["invariant", val]);
    }
    options = [
      `model:${model}`,
      ...checking.map(([key, val]) => `${key}:${Buffer.byteLength(val, "utf8")}:${val}`),
      ...options,
    ];
  }
  const sources = [...files.entries()]
    .sort((a, b) => (a[0] < b[0] ? -1 : 1))
    .map(([name, data]) => `${name} ${sha256Hex(data)}`)
    .join("\n");
  const configBuf = Buffer.concat([settings, Buffer.from(options.join("\n"), "utf8")]);
  return [sha256Hex(Buffer.from(sources, "utf8")), sha256Hex(configBuf)];
}

export function inputs(configs: ConfigEntry[], packages: PackageHashes[]): string {
  const pyConfigs = configs.map(([n, c, j]) => new PyTuple([n, c, j]));
  const pyPackages = packages.map(([s, c]) => new PyTuple([s, c]));
  return sha256Hex(Buffer.from(pyRepr(new PyTuple([pyConfigs, pyPackages])), "utf8"));
}

export function table(inputHash: string, rows: string, ids: string[]): string {
  const stamp = [inputHash, ...ids].join(" ");
  const digest = sha256Hex(Buffer.from(`${stamp}\n${rows}`, "utf8"));
  return `${HEADER}${RULE}${rows}\n${STAMP}${digest} ${stamp} -->\n`;
}

export function unpack(text: string): [string, string | null, Map<string, string>] {
  const headerIdx = text.indexOf(HEADER);
  if (headerIdx < 0) return [text, null, new Map()];
  const prose = text.slice(0, headerIdx);
  const body = text.slice(headerIdx + HEADER.length);
  const stampMarker = `\n${STAMP}`;
  const stampIdx = body.indexOf(stampMarker);
  if (stampIdx < 0) return [prose, null, new Map()];
  const rowsRaw = body.slice(0, stampIdx);
  const stamp = body.slice(stampIdx + stampMarker.length);
  const rows = rowsRaw.startsWith(RULE) ? rowsRaw.slice(RULE.length) : rowsRaw;
  const parts = stamp.trim().split(/\s+/);
  const lines = rows.match(/[^\n]*\n|[^\n]+/g) || [];
  if (parts.length !== lines.length + 3 || parts.length < 4) {
    return [prose, null, new Map()];
  }
  const inputHash = parts[1];
  const ids = parts.slice(2, -1);
  if (
    HEADER + body !== table(inputHash, rows, ids) ||
    ids.some(
      (id, i) =>
        !/^[0-9a-f]{64}$/.test(id) ||
        lines[i].split(" | ").length - 1 !== 6 ||
        !lines[i].endsWith(` | \`${id.slice(0, 12)}\` |\n`),
    )
  ) {
    return [prose, null, new Map()];
  }
  const map = new Map<string, string>();
  ids.forEach((id, i) => {
    const col = lines[i].split(" | ", 1)[0];
    map.set(`${col}\0${id}`, lines[i]);
  });
  return [prose, inputHash, map];
}

function check(group: string, configs: ConfigEntry[], inputHash: string): void {
  const file = path.posix.join(group, "RESULTS.md");
  if (!fs.existsSync(file) || !fs.statSync(file).isFile()) {
    throw new Error("missing RESULTS.md");
  }
  const [, recorded, rows] = unpack(fs.readFileSync(file, "utf8"));
  const recordedKeys = [...rows.keys()].map((k) => k.split("\0", 1)[0]);
  const expectedKeys = configs.map(([n, c]) => `| \`${label(n, c)}\``);
  if (recorded !== inputHash || JSON.stringify(recordedKeys) !== JSON.stringify(expectedKeys)) {
    throw new Error("stale or malformed RESULTS.md");
  }
}

function coordinator(): string {
  const out = command("wrq", ["config", "show"]);
  const match = /^url = (https?:\/\/\S+)/m.exec(out);
  if (!match) {
    throw new Error("configure the coordinator HTTP URL with wrq config set url");
  }
  return match[1].replace(/\/+$/, "");
}

function figures(output: string, distinct: string, generated: string, depth: string): [string, string, string] {
  const counts = [...output.matchAll(/^([\d,]+) states generated, ([\d,]+) distinct states found,/gm)];
  const depths = [...output.matchAll(/^The depth of the complete state graph search is (\d+)\./gm)];
  let d = distinct;
  let g = generated;
  if (counts.length > 0) {
    const last = counts[counts.length - 1];
    g = last[1].replaceAll(",", "");
    d = last[2].replaceAll(",", "");
  }
  return [d, g, depths.length > 0 ? depths[depths.length - 1][1] : depth];
}

export function runConfig(
  url: string,
  name: string,
  cfg: string | null,
  job: JobRecord,
  hashes: PackageHashes,
  previous: Map<string, string>,
  spawnFn: typeof spawnSync = spawnSync,
): [string, string] {
  const jobFile = jobFileFor(name);
  const fileArgs = jobFile !== ".wrq.toml" ? ["-f", jobFile] : [];
  const cfgArgs = cfg ? ["--config", cfg] : [];
  const submission = command("wrq", ["submit", ...fileArgs, name, "--json", ...cfgArgs], { timeout: 120_000 });
  const parsedSub = JSON.parse(submission) as Array<{ id?: string }>;
  if (!Array.isArray(parsedSub) || parsedSub.length !== 1 || !/^[0-9a-f]{64}$/.test(parsedSub[0]?.id || "")) {
    throw new Error(`${label(name, cfg)}: invalid submission response`);
  }
  const jobId = parsedSub[0].id!;
  const expected = String(job.must_fail || "");
  const witness = expected.startsWith(UNREACHED);
  let wait: ReturnType<typeof spawnSync>;
  while (true) {
    wait = spawnFn("wrq", ["wait", jobId], { timeout: 480_000, encoding: "utf8" });
    if (wait.error && (wait.error as NodeJS.ErrnoException).code === "ETIMEDOUT") {
      console.error(`${label(name, cfg)}: still waiting for ${jobId}`);
      continue;
    }
    break;
  }
  if (wait.status !== 0) {
    const combined = `${wait.stdout || ""}${wait.stderr || ""}`;
    console.error(combined.slice(-4000));
    throw new Error(`${label(name, cfg)}: ${jobId} did not end as headed (exit ${wait.status})`);
  }
  const jobUrl = `${url}/api/v1/jobs/${jobId}`;
  const record = JSON.parse(
    command("curl", ["--fail", "--silent", "--show-error", "--max-time", "30", jobUrl]),
  ) as {
    id?: string;
    state?: string;
    outcome?: string;
    expected?: string;
    elapsed_s?: number;
    tla?: {
      running_s?: number;
      run?: { spec_hash?: string; config_hash?: string };
      progress?: { distinct?: number; generated?: number; depth?: number };
    };
  };
  const identity = record.id;
  const state = record.state;
  const verdict = record.outcome;
  const spec = record.tla?.run?.spec_hash;
  const config = record.tla?.run?.config_hash;
  const actual = record.expected ?? "-";
  const distinct0 = record.tla?.progress?.distinct != null ? String(record.tla.progress.distinct) : "—";
  const generated0 = record.tla?.progress?.generated != null ? String(record.tla.progress.generated) : "—";
  const depth0 = record.tla?.progress?.depth != null ? String(record.tla.progress.depth) : "—";
  const seconds =
    record.tla?.running_s != null
      ? String(record.tla.running_s)
      : record.elapsed_s != null
        ? String(record.elapsed_s)
        : "—";

  if (identity !== jobId || spec !== hashes[0] || config !== hashes[1]) {
    throw new Error(`${label(name, cfg)}: queue input hashes do not match for ${jobId}`);
  }
  if (state !== "ended" || verdict !== "passed") {
    throw new Error(`${label(name, cfg)}: ${jobId} ended ${verdict}, not as headed`);
  }
  const propertyName =
    actual === "a deadlock is reached" ? "deadlock" : actual.replace(/ is violated$/, "");
  if (expected && propertyName !== expected) {
    throw new Error(`${label(name, cfg)}: ${jobId} did not report the expected property ${expected}`);
  }
  const traceUrl = `${jobUrl}/log/raw`;
  const rawResp = command("curl", [
    "--silent",
    "--show-error",
    "--max-time",
    "120",
    "--write-out",
    "\n%{http_code}",
    traceUrl,
  ]);
  const splitIdx = rawResp.lastIndexOf("\n");
  let output = splitIdx >= 0 ? rawResp.slice(0, splitIdx) : "";
  const status = splitIdx >= 0 ? rawResp.slice(splitIdx + 1) : rawResp;
  const linksTrace = !cfg && Boolean(expected);
  if (status === "410") {
    if (witness || linksTrace) {
      const reused = previous.get(`| \`${label(name, cfg)}\`\0${jobId}`);
      if (reused) return [reused, jobId];
      throw new Error(`${label(name, cfg)}: expired raw trace for ${jobId}; no verified row to reuse`);
    }
    output = "";
  } else if (status !== "200") {
    throw new Error(`${label(name, cfg)}: raw log for ${jobId} returned HTTP ${status}`);
  }
  let outcome = "passes";
  if (witness) {
    const states = [...output.matchAll(/^State (\d+):/gm)].map((m) => Number.parseInt(m[1], 10));
    if (states.length === 0 || states.some((n, i) => n !== i + 1)) {
      throw new Error(`${label(name, cfg)}: ${jobId} has no complete retained witness trace`);
    }
    const steps = states.length - 1;
    const unit = steps === 1 ? "step" : "steps";
    outcome = `witness \`${expected.slice(UNREACHED.length)}\` reached in ${steps} ${unit}`;
  } else if (propertyName !== "-") {
    outcome = `fails as headed (\`${propertyName}\`)`;
  }
  if (linksTrace) {
    // Keep the configured manager address out of the committed evidence.
    outcome += ` ([raw trace](https://wrq.example.test/api/v1/jobs/${jobId}/log/raw))`;
  }
  const [distinct, generated, depth] = figures(output, distinct0, generated0, depth0);
  const elapsed = seconds !== "—" ? `${seconds} s` : seconds;
  const row = `| \`${label(name, cfg)}\` | ${outcome} | ${distinct} | ${generated} | ${depth} | ${elapsed} | \`${jobId.slice(0, 12)}\` |\n`;
  return [row, jobId];
}

function generate(
  group: string,
  configs: ConfigEntry[],
  packages: PackageHashes[],
  inputHash: string,
  url: string,
): void {
  const file = path.posix.join(group, "RESULTS.md");
  if (!fs.existsSync(file) || !fs.statSync(file).isFile()) {
    throw new Error("missing RESULTS.md; write the heading and run paragraph first");
  }
  const old = fs.readFileSync(file, "utf8");
  let [prose, , previous] = unpack(old);
  const rows: string[] = [];
  const ids: string[] = [];
  configs.forEach(([name, cfg, job], i) => {
    const [row, jobId] = runConfig(url, name, cfg, job, packages[i], previous);
    process.stdout.write(row);
    rows.push(row);
    ids.push(jobId);
  });
  const latestConfigs = discover().get(group);
  const latestPackages = (latestConfigs || []).map(([, c, j]) => packageModel(group, c, j));
  if (
    JSON.stringify(latestConfigs) !== JSON.stringify(configs) ||
    JSON.stringify(latestPackages) !== JSON.stringify(packages)
  ) {
    throw new Error("inputs changed during submission; run again");
  }
  if (fs.readFileSync(file, "utf8") !== old) {
    throw new Error("RESULTS.md changed during submission; run again");
  }
  if (!old.includes(HEADER)) {
    prose = `${prose.replace(/\n+$/, "")}\n\n`;
  }
  const text = prose + table(inputHash, rows.join(""), ids);
  if (text !== old) {
    fs.mkdirSync("tmp", { recursive: true });
    const tmpFile = path.join("tmp", `models-results.${process.pid}.${Date.now()}.tmp`);
    fs.writeFileSync(tmpFile, text);
    fs.renameSync(tmpFile, file);
  }
}

export function main(argv: string[] = process.argv.slice(2)): number {
  let checkMode = false;
  let model: string | null = null;
  for (const arg of argv) {
    if (arg === "--check") checkMode = true;
    else if (arg === "--") continue;
    else if (arg.startsWith("-")) {
      console.error(`error: unknown option ${arg}`);
      return 2;
    } else if (model === null) {
      model = arg;
    } else {
      console.error(`error: unexpected argument ${arg}`);
      return 2;
    }
  }
  let groups = discover();
  if (model) {
    const target = path.posix.join("models", model);
    groups = new Map([...groups.entries()].filter(([p]) => p === target || isRelativeTo(p, target)));
  }
  if (groups.size === 0) {
    console.error("error: no matching model under models/");
    return 2;
  }
  const url = checkMode ? null : coordinator();
  let failed = false;
  for (const [group, configs] of groups.entries()) {
    try {
      const labels = configs.map(([n, c]) => label(n, c));
      if (labels.length === 0 || labels.length !== new Set(labels).size) {
        throw new Error("declare nonempty, uniquely named configurations in .wrq.toml");
      }
      const declared = new Set(configs.filter(([, c]) => c).map(([, c]) => path.posix.join(group, c!)));
      const undeclared = globSimple(group, "*.cfg").filter((p) => !declared.has(p));
      if (undeclared.length > 0) {
        const missing = undeclared.map((p) => path.posix.basename(p)).sort().join(", ");
        throw new Error(`configurations missing from .wrq.toml: ${missing}`);
      }
      const packages = configs.map(([, c, j]) => packageModel(group, c, j));
      const inputHash = inputs(configs, packages);
      if (checkMode) {
        check(group, configs, inputHash);
      } else {
        generate(group, configs, packages, inputHash, url!);
      }
    } catch (error) {
      const rel = path.posix.relative("models", group);
      console.error(`error: ${group}: ${(error as Error).message}; refresh with just models-results ${rel}`);
      if (!checkMode) return 1;
      failed = true;
    }
  }
  return failed ? 1 : 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
