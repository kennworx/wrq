#!/usr/bin/env node
// Check that the unified model-check image copies the inputs embedded in its wrq binary.
import fs from "node:fs";
import path from "node:path";

function embeddedPaths(source: string): string[] {
  let text = fs.readFileSync(source, "utf8");
  let macros = "include_str|include_bytes";
  for (const recipe of [
    'include_str!(concat!("../../../../", $path))',
    'include_str!(concat!("../../../", $path))',
  ]) {
    if (text.includes(recipe)) {
      macros += "|recipe";
      text = text.split(recipe).join("");
    }
  }
  const closing: Record<string, string> = { "(": ")", "{": "}", "[": "]" };
  const macroRe = new RegExp(`\\b(${macros})\\s*!\\s*([({\\[])\\s*`, "g");
  const out: string[] = [];
  for (const match of text.matchAll(macroRe)) {
    const end = closing[match[2]].replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const rest = text.slice((match.index ?? 0) + match[0].length);
    const literal = new RegExp(`^"([^"\\n]+)"\\s*,?\\s*${end}`).exec(rest);
    if (!literal) {
      console.error(`error: ${source}: unrecognized include path; update the model image input check`);
      process.exit(1);
    }
    const base = match[1] === "recipe" ? "" : path.posix.dirname(source.split(path.sep).join("/"));
    out.push(path.posix.normalize(path.posix.join(base, literal[1])));
  }
  return out;
}

function copiedPaths(dockerfile: string): string[] {
  let inWrq = false;
  let workdir = "/";
  const copies: string[] = [];
  const raw = fs.readFileSync(dockerfile, "utf8").replace(/\\\n/g, " ");
  for (const line of raw.split(/\r?\n/)) {
    const fields = line.trim().split(/\s+/).filter(Boolean);
    if (fields.length === 0) continue;
    if (fields[0] === "FROM") {
      if (inWrq) break;
      inWrq = fields.length >= 2 && fields[fields.length - 2] === "AS" && fields[fields.length - 1] === "wrq";
    } else if (inWrq && fields[0] === "RUN" && /\bcargo\s+build\b/.test(line)) {
      return copies;
    } else if (inWrq && fields[0] === "WORKDIR") {
      workdir = path.posix.join(workdir, fields[1]);
    } else if (inWrq && fields[0] === "COPY" && !fields[1].startsWith("--")) {
      const last = fields[fields.length - 1];
      const destination = path.posix.normalize(path.posix.join(workdir, last));
      for (const name of fields.slice(1, -1)) {
        const source = path.posix.normalize(name);
        let target = destination;
        const isFile = fs.existsSync(source) && fs.statSync(source).isFile();
        if (isFile && last.endsWith("/")) {
          target = path.posix.join(target, path.posix.basename(source));
        }
        if (target === `/src/${source}`) {
          copies.push(source);
        }
      }
    }
  }
  console.error(`error: ${dockerfile}: no cargo build in wrq stage`);
  process.exit(1);
}

function walkRs(dir: string, out: string[] = []): string[] {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      // Test fragments under tests/ are not compiled into the release binary.
      if (entry.name !== "tests") walkRs(full, out);
    } else if (entry.name.endsWith(".rs")) {
      out.push(full);
    }
  }
  return out;
}

const inputs = new Map<string, string>();
for (const entry of fs.readdirSync("crates", { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
  if (!entry.isDirectory()) continue;
  for (const source of walkRs(path.join("crates", entry.name, "src"))) {
    if (source.endsWith("_tests.rs")) continue;
    for (const rel of embeddedPaths(source)) {
      if (!rel.startsWith("crates/")) {
        inputs.set(rel, source);
      }
    }
  }
}

const errors: string[] = [];
for (const kind of ["model-check"]) {
  const dockerfile = `docker.compose/${kind}.Dockerfile`;
  const copies = copiedPaths(dockerfile);
  for (const [rel, source] of [...inputs.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    const isFile = fs.existsSync(rel) && fs.statSync(rel).isFile();
    const covered = copies.some((copy) => {
      if (rel === copy) return true;
      return fs.existsSync(copy) && fs.statSync(copy).isDirectory() && rel.startsWith(`${copy}/`);
    });
    if (!isFile || !covered) {
      errors.push(`error: ${dockerfile} wrq stage does not copy ${rel} (embedded by ${source})`);
    }
  }
}

if (errors.length > 0) {
  console.error(errors.join("\n"));
  process.exit(1);
}
console.log(`${inputs.size} external Rust inputs copied into model-check image`);
