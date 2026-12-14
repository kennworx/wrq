#!/usr/bin/env node
// Best-effort equality only: naming a context disposable remains the trust boundary.
import fs from "node:fs";

function endpoint(value: string): string {
  let parsed: URL;
  try {
    parsed = new URL(value);
  } catch {
    throw new Error("unknown Docker endpoint");
  }
  const scheme = parsed.protocol.slice(0, -1).toLowerCase();
  if (scheme === "unix" && !parsed.hostname && parsed.pathname.startsWith("/")) {
    let real: string;
    try {
      real = fs.realpathSync(parsed.pathname);
    } catch {
      real = parsed.pathname;
    }
    return `unix:${real}`;
  }
  if ((scheme === "ssh" || scheme === "tcp") && parsed.hostname) {
    const host = parsed.hostname.toLowerCase().replace(/\.+$/, "");
    const port = parsed.port || (scheme === "ssh" ? "22" : "2375");
    return `${scheme}:${host}:${port}`;
  }
  throw new Error("unknown Docker endpoint");
}

try {
  const [, , selectedArg, productionArg, runnerSocketArg] = process.argv;
  if (!selectedArg || !productionArg || !runnerSocketArg) {
    process.exit(2);
  }
  const selected = endpoint(selectedArg);
  const production = endpoint(productionArg);
  const runnerSocket = endpoint(`unix://${runnerSocketArg}`);
  process.exit(selected === production || selected === runnerSocket ? 1 : 0);
} catch {
  // Unknown endpoint forms are refused, not silently treated as different.
  process.exit(2);
}
