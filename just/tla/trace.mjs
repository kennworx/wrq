#!/usr/bin/env node
// Parse and inspect TLC and tlx model-checking logs (including wrq --replay logs).
// Supports --summary [--json], --state <idx|first|last> [--var <name>], --diff <i1> <i2>, and --track <var>.

import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

export function parseLog(text) {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  const engine = /^tlx version /m.test(text)
    ? "tlx"
    : /^TLC2 Version /m.test(text)
      ? "tlc"
      : "unknown";

  let violationType = null;
  let violationName = null;
  let parseError = null;
  let lasso = null;
  const stats = {
    generated: null,
    distinct: null,
    queue: null,
    depth: null,
    duration: null,
    optimizationReduced: false,
  };

  for (const line of lines) {
    let m;
    if ((m = line.match(/^Error: Invariant (\S+) is violated\./))) {
      violationType = "invariant";
      violationName = m[1];
    } else if (/^Error: Temporal properties were violated\./.test(line)) {
      violationType = "temporal_property";
    } else if (/^Error: Deadlock reached\./.test(line)) {
      violationType = "deadlock";
    } else if (/^Error: Parsing or semantic analysis failed\./.test(line)) {
      violationType = "parse_error";
    } else if (/^Error: Action property /.test(line)) {
      violationType = "action_property";
    } else if (
      !violationType &&
      /^Error: Attempted to apply|^Error: The exception was|^Error: /.test(line) &&
      !/^Error: The behavior up to this point is:/.test(line)
    ) {
      violationType = "runtime_error";
      violationName = line.replace(/^Error:\s*/, "").trim();
    }

    if (!parseError && /^[^ ]+\.tla:\d+:\d+:/.test(line)) {
      parseError = line.trim();
    }

    if (
      (m = line.match(
        /^([0-9,]+) states generated, ([0-9,]+) distinct states found, ([0-9,]+) states left on queue(\s*\(optimization-reduced\))?\./
      ))
    ) {
      stats.generated = Number(m[1].replace(/,/g, ""));
      stats.distinct = Number(m[2].replace(/,/g, ""));
      stats.queue = Number(m[3].replace(/,/g, ""));
      stats.optimizationReduced = Boolean(m[4]);
    } else if (
      (m = line.match(/^The depth of the complete state graph search is ([0-9,]+)\./))
    ) {
      stats.depth = Number(m[1].replace(/,/g, ""));
    } else if ((m = line.match(/^Finished in ([^ ]+) at /))) {
      stats.duration = m[1];
    } else if ((m = line.match(/^Back to state (\d+):\s*(.+)$/))) {
      lasso = { kind: "back_to_state", loopStart: Number(m[1]), action: m[2].trim() };
    } else if (/^Stuttering$/.test(line.trim())) {
      lasso = { kind: "stuttering", loopStart: null, action: null };
    }
  }

  if (!violationType && /^Model checking completed\. No error has been found\./m.test(text)) {
    violationType = "none";
  }

  const states = [];
  let current = null;
  let currentVar = null;

  const flushVar = () => {
    if (current && currentVar) {
      current.vars[currentVar.name] = currentVar.lines.join("\n").trim();
      currentVar = null;
    }
  };
  const flushState = () => {
    flushVar();
    if (current) {
      states.push(current);
      current = null;
    }
  };

  for (const line of lines) {
    const stateMatch = line.match(/^State (\d+):\s*<(.+)>$/);
    if (stateMatch) {
      flushState();
      const rawAction = stateMatch[2].trim();
      const actionName = rawAction.startsWith("Initial predicate")
        ? "Initial"
        : rawAction.replace(/\s+line\s+\d+.*$/, "").trim();
      current = {
        index: Number(stateMatch[1]),
        action: actionName,
        rawAction,
        vars: {},
      };
      continue;
    }
    if (!current) continue;

    if (
      line.trim() === "" ||
      /^[0-9,]+ states generated,|^Back to state |^Stuttering$|^Finished in |^wrq: /.test(line)
    ) {
      flushState();
      continue;
    }

    const varMatch = line.match(/^\/\\\s+([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/);
    if (varMatch) {
      flushVar();
      currentVar = { name: varMatch[1], lines: [varMatch[2]] };
    } else if (currentVar) {
      currentVar.lines.push(line);
    } else {
      const singleVar = line.match(/^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/);
      if (singleVar) {
        currentVar = { name: singleVar[1], lines: [singleVar[2]] };
      }
    }
  }
  flushState();

  if (lasso && lasso.kind === "stuttering" && states.length > 0) {
    lasso.loopStart = states[states.length - 1].index;
  }

  return {
    engine,
    violationType,
    violationName,
    parseError,
    traceLength: states.length,
    actions: states.map((s) => s.action),
    stats,
    lasso,
    states,
  };
}

export function resolveIndex(states, spec) {
  if (states.length === 0) throw new Error("log contains no counterexample states");
  if (spec === "first") return 0;
  if (spec === "last") return states.length - 1;
  const n = Number(spec);
  if (!Number.isInteger(n) || n === 0) {
    throw new Error(`invalid state index '${spec}' (use 1..${states.length}, -1..-${states.length}, first, or last)`);
  }
  const idx = n > 0 ? n - 1 : states.length + n;
  if (idx < 0 || idx >= states.length) {
    throw new Error(`state index ${spec} out of range (1..${states.length})`);
  }
  return idx;
}

export function diffStates(s1, s2) {
  const keys = new Set([...Object.keys(s1.vars), ...Object.keys(s2.vars)]);
  const changed = [];
  for (const k of [...keys].sort()) {
    if (s1.vars[k] !== s2.vars[k]) {
      changed.push({ name: k, before: s1.vars[k] ?? "<unset>", after: s2.vars[k] ?? "<unset>" });
    }
  }
  return changed;
}

export function trackVariable(states, varName) {
  const changes = [];
  let prev;
  for (const s of states) {
    const val = s.vars[varName];
    if (val === undefined && prev === undefined) continue;
    if (changes.length === 0 || val !== prev) {
      changes.push({ state: s.index, action: s.action, value: val ?? "<unset>" });
      prev = val;
    }
  }
  return changes;
}

function usage() {
  console.error(
    "Usage: just tla-trace <log> [--summary [--json]] | [--state <idx|first|last> [--var <name>]] | [--diff <i1> <i2>] | [--track <var>]"
  );
  process.exit(2);
}

const isMain = process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href;
if (isMain) {
  const args = process.argv.slice(2);
  if (args.length < 1) usage();
  const logPath = args[0];
  const rest = args.slice(1);
  const parsed = parseLog(readFileSync(logPath, "utf8"));

  if (rest.length === 0 || rest.includes("--summary")) {
    const summary = {
      engine: parsed.engine,
      violation_type: parsed.violationType,
      violation_name: parsed.violationName,
      parse_error: parsed.parseError,
      trace_length: parsed.traceLength,
      actions: parsed.actions,
      statistics: parsed.stats,
      lasso: parsed.lasso,
    };
    if (rest.includes("--json")) {
      console.log(JSON.stringify(summary, null, 2));
    } else {
      console.log(`Engine: ${summary.engine}`);
      console.log(
        `Outcome: ${summary.violation_type ?? "unknown"}${summary.violation_name ? ` (${summary.violation_name})` : ""}`
      );
      if (summary.parse_error) console.log(`Parse error: ${summary.parse_error}`);
      if (summary.trace_length > 0) {
        console.log(`Trace length: ${summary.trace_length}`);
        console.log(`Actions: ${summary.actions.join(" -> ")}`);
      }
      if (summary.lasso) {
        console.log(`Lasso: ${summary.lasso.kind} (loopStart=${summary.lasso.loopStart})`);
      }
      if (summary.statistics.generated !== null) {
        console.log(
          `Stats: ${summary.statistics.generated} generated, ${summary.statistics.distinct} distinct, queue ${summary.statistics.queue}, depth ${summary.statistics.depth ?? "?"}, time ${summary.statistics.duration ?? "?"}${summary.statistics.optimizationReduced ? " (optimization-reduced)" : ""}`
        );
      }
    }
  } else if (rest[0] === "--state") {
    if (rest.length < 2) usage();
    const s = parsed.states[resolveIndex(parsed.states, rest[1])];
    const varFlag = rest.indexOf("--var");
    console.log(`State ${s.index}: <${s.action}>`);
    if (varFlag !== -1 && rest[varFlag + 1]) {
      const name = rest[varFlag + 1];
      if (!(name in s.vars)) {
        console.error(`variable '${name}' not found in State ${s.index}`);
        process.exit(1);
      }
      console.log(`${name} = ${s.vars[name]}`);
    } else {
      for (const k of Object.keys(s.vars).sort()) {
        console.log(`/\\ ${k} = ${s.vars[k]}`);
      }
    }
  } else if (rest[0] === "--diff") {
    if (rest.length < 3) usage();
    const s1 = parsed.states[resolveIndex(parsed.states, rest[1])];
    const s2 = parsed.states[resolveIndex(parsed.states, rest[2])];
    const changed = diffStates(s1, s2);
    console.log(`State ${s1.index} (${s1.action}) -> State ${s2.index} (${s2.action}): ${changed.length} changed`);
    for (const c of changed) {
      console.log(`  ${c.name}:`);
      console.log(`    before: ${c.before}`);
      console.log(`    after:  ${c.after}`);
    }
  } else if (rest[0] === "--track") {
    if (rest.length < 2) usage();
    const changes = trackVariable(parsed.states, rest[1]);
    if (changes.length === 0) {
      console.error(`variable '${rest[1]}' not found in trace`);
      process.exit(1);
    }
    for (const c of changes) {
      console.log(`State ${c.state} (${c.action}): ${rest[1]} = ${c.value}`);
    }
  } else {
    usage();
  }
}
