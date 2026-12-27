#!/usr/bin/env node
import assert from "node:assert/strict";
import { diffStates, parseLog, resolveIndex, trackVariable } from "./trace.mjs";

const tlxLog = `tlx version 0.4.0
Error: Invariant NoPrematureRelease is violated.
Error: The behavior up to this point is:
State 1: <Initial predicate>
/\\ pos = 0
/\\ applied = <<0, 0>>

State 2: <Write(a) line 86, col 5 to line 95, col 74 of module RecordlessCancel>
/\\ pos = 1
/\\ applied = <<1, 0>>

State 3: <Write(a) line 86, col 5 to line 95, col 74 of module RecordlessCancel>
/\\ pos = 1
/\\ applied = <<2, 0>>

336 states generated, 183 distinct states found, 111 states left on queue (optimization-reduced).
The depth of the complete state graph search is 7.
Finished in 00s at (2026-12-28 00:00:00)
wrq: job abc passed (exit 0)
`;

const parsed = parseLog(tlxLog);
assert.equal(parsed.engine, "tlx");
assert.equal(parsed.violationType, "invariant");
assert.equal(parsed.violationName, "NoPrematureRelease");
assert.equal(parsed.traceLength, 3);
assert.deepEqual(parsed.actions, ["Initial", "Write(a)", "Write(a)"]);
assert.equal(parsed.stats.generated, 336);
assert.equal(parsed.stats.distinct, 183);
assert.equal(parsed.stats.queue, 111);
assert.equal(parsed.stats.depth, 7);
assert.equal(parsed.stats.optimizationReduced, true);

assert.equal(resolveIndex(parsed.states, "last"), 2);
assert.equal(resolveIndex(parsed.states, "-2"), 1);
const diff = diffStates(parsed.states[1], parsed.states[2]);
assert.deepEqual(diff, [{ name: "applied", before: "<<1, 0>>", after: "<<2, 0>>" }]);

const tracked = trackVariable(parsed.states, "pos");
assert.deepEqual(tracked, [
  { state: 1, action: "Initial", value: "0" },
  { state: 2, action: "Write(a)", value: "1" },
]);

const lassoLog = `TLC2 Version 2026.12.16.022133
Error: Temporal properties were violated.
Error: The behavior up to this point is:
State 1: <Initial predicate>
/\\ x = 0

State 2: <Step line 5, col 1 of module Lasso>
/\\ x = 1

Back to state 1: <Step line 5, col 1 of module Lasso>
10 states generated, 2 distinct states found, 0 states left on queue.
Finished in 01s at (2026-12-28 00:00:00)
`;
const parsedLasso = parseLog(lassoLog);
assert.equal(parsedLasso.engine, "tlc");
assert.equal(parsedLasso.violationType, "temporal_property");
assert.deepEqual(parsedLasso.lasso, {
  kind: "back_to_state",
  loopStart: 1,
  action: "<Step line 5, col 1 of module Lasso>",
});

const parseErrLog = `tlx version 0.4.0
model/BadSpec.tla:5:14: Unknown operator: \`UnknownOp'.
Error: Parsing or semantic analysis failed.
`;
const parsedErr = parseLog(parseErrLog);
assert.equal(parsedErr.violationType, "parse_error");
assert.match(parsedErr.parseError, /BadSpec\.tla:5:14/);

console.log("trace-test: ok");
