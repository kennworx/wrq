#!/usr/bin/env node
// Convert an NDJSON execution trace into a TLA+ TraceData module (TraceLog == << ... >>)
// for fast tlx-native replay without Json/IOUtils community modules.

import { readFileSync, writeFileSync } from "node:fs";
import { basename } from "node:path";
import { pathToFileURL } from "node:url";

export function toTlaValue(val) {
  if (val === null || val === undefined) return '"null"';
  if (typeof val === "boolean") return val ? "TRUE" : "FALSE";
  if (typeof val === "number") {
    if (!Number.isFinite(val)) throw new Error(`non-finite number in trace: ${val}`);
    return String(val);
  }
  if (typeof val === "string") {
    return `"${val.replace(/\\/g, "\\\\").replace(/"/g, '\\"').replace(/\n/g, "\\n").replace(/\r/g, "\\r").replace(/\t/g, "\\t")}"`;
  }
  if (Array.isArray(val)) {
    return `<<${val.map(toTlaValue).join(", ")}>>`;
  }
  if (typeof val === "object") {
    const entries = Object.keys(val)
      .sort()
      .map((k) => {
        if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(k)) {
          throw new Error(`record key '${k}' is not a valid TLA+ identifier`);
        }
        return `${k} |-> ${toTlaValue(val[k])}`;
      });
    return entries.length === 0 ? "[x \\in {} |-> x]" : `[${entries.join(", ")}]`;
  }
  throw new Error(`unsupported JSON value type: ${typeof val}`);
}

export function ndjsonToTlaModule(ndjsonText, moduleName = "TraceData") {
  const lines = ndjsonText
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((l) => l.trim())
    .filter((l) => l.length > 0);
  const records = lines.map((line, idx) => {
    try {
      return toTlaValue(JSON.parse(line));
    } catch (err) {
      throw new Error(`line ${idx + 1}: ${err.message}`);
    }
  });
  const body = records.length === 0 ? "<<>>" : `<<\n  ${records.join(",\n  ")}\n>>`;
  return `---- MODULE ${moduleName} ----\n\\* Generated from NDJSON trace for wrq trace validation.\nTraceLog == ${body}\n====\n`;
}

const isMain = process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href;
if (isMain) {
  const args = process.argv.slice(2);
  if (args.length < 1 || args.length > 2) {
    console.error("Usage: just tla-trace-data <trace.ndjson> [out.tla]");
    process.exit(2);
  }
  const [inPath, outPath] = args;
  const moduleName = outPath ? basename(outPath, ".tla") : "TraceData";
  const tla = ndjsonToTlaModule(readFileSync(inPath, "utf8"), moduleName);
  if (outPath) {
    writeFileSync(outPath, tla, "utf8");
  } else {
    process.stdout.write(tla);
  }
}
