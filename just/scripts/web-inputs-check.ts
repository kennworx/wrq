#!/usr/bin/env node
// Check external UI test path literals against the runner web stage's COPYs.
import fs from "node:fs";
import path from "node:path";

const root = process.argv[2] || ".";
const dockerfile = fs.readFileSync(path.join(root, "docker/runner.Dockerfile"), "utf8").split(/\r?\n/);
const nodeVersion = fs.readFileSync(path.join(root, "just/deps/node.version"), "utf8").trim();

const copies: Array<[string, string]> = [];
let inWeb = false;
let webImage: string | null = null;
let workdir: string | null = null;
let sawTests = false;

for (const line of dockerfile) {
  const fromWeb = /^FROM\s+(\S+)\s+AS\s+web\s*$/i.exec(line);
  if (fromWeb) {
    inWeb = true;
    webImage = fromWeb[1];
    continue;
  }
  if (inWeb && /^FROM\s/i.test(line)) {
    break;
  }
  if (inWeb && line.startsWith("WORKDIR ")) {
    workdir = line.slice("WORKDIR ".length).trim();
  }
  if (inWeb && /^RUN\s+just\s+web-test\s*$/.test(line)) {
    sawTests = true;
    break;
  }
  if (inWeb && line.startsWith("COPY ")) {
    const fields = line.trim().split(/\s+/).slice(1);
    if (fields.length === 2 && !fields[0].startsWith("--")) {
      const [src, dst] = fields;
      const absolute = path.posix.join(workdir || "/", dst);
      copies.push([src, absolute]);
    }
  }
}

const errors: string[] = [];
const normalizedWebImage = (webImage || "").replace(/^mirror\.gcr\.io\/library\//, "");
if (!normalizedWebImage.startsWith(`node:${nodeVersion}-`)) {
  errors.push(`runner web stage must use the gate's Node ${nodeVersion}`);
}
if (!sawTests || workdir !== "/src") {
  errors.push("runner web stage must run just web-test with WORKDIR /src");
}
if (!copies.some(([src, dst]) => src === "just/web.justfile" && dst === "/src/justfile")) {
  errors.push("runner web stage must copy the shared just/web.justfile before tests");
}

function walkTests(dir: string, out: string[] = []): string[] {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      walkTests(full, out);
    } else if (/\.ts[^/]*$/.test(entry.name)) {
      out.push(full);
    }
  }
  return out;
}

for (const testFile of walkTests(path.join(root, "ui/tests"))) {
  const lines = fs.readFileSync(testFile, "utf8").split(/\r?\n/);
  lines.forEach((line, idx) => {
    const number = idx + 1;
    // Imports resolve relative to the test module, not the UI working directory.
    if (/^\s*(import|export)\b/.test(line) || /\bvi\.mock\(/.test(line)) {
      return;
    }
    for (const match of line.matchAll(/(["'`])(\.\.\/[^"'`\n]+)\1/g)) {
      const literal = match[2];
      const destination = path.posix.normalize(path.posix.join("/src/ui", literal));
      if (destination === "/src/ui" || destination.startsWith("/src/ui/")) {
        continue;
      }
      const source = path.posix.normalize(path.posix.join("ui", literal));
      const found = copies.some(([src, dst]) => {
        const normSrc = path.posix.normalize(src);
        const normDst = path.posix.normalize(dst);
        if (normSrc === source && normDst === destination) return true;
        if (
          src.endsWith("/") &&
          dst.endsWith("/") &&
          source.startsWith(`${normSrc}/`) &&
          destination === path.posix.join(dst, source.slice(normSrc.length + 1))
        ) {
          return true;
        }
        return false;
      });
      if (!found) {
        errors.push(`${testFile}:${number}: ${literal} is not copied into the web stage before tests`);
      }
    }
  });
}

if (errors.length > 0) {
  console.error(errors.join("\n"));
  process.exit(1);
}
