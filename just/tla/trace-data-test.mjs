#!/usr/bin/env node
import assert from "node:assert/strict";
import { ndjsonToTlaModule, toTlaValue } from "./trace-data.mjs";

assert.equal(toTlaValue(true), "TRUE");
assert.equal(toTlaValue(false), "FALSE");
assert.equal(toTlaValue(null), '"null"');
assert.equal(toTlaValue(42), "42");
assert.equal(toTlaValue('a"b\\c'), '"a\\"b\\\\c"');
assert.equal(toTlaValue([1, "x"]), '<<1, "x">>');
assert.equal(toTlaValue({ b: 2, a: "hi" }), '[a |-> "hi", b |-> 2]');

const ndjson = `{"event": "Claim", "node": "a"}
{"event": "Write", "node": "a", "end": 2, "ok": true}
`;
const mod = ndjsonToTlaModule(ndjson, "TraceData");
assert.match(mod, /^---- MODULE TraceData ----/);
assert.match(mod, /\[event \|-> "Claim", node \|-> "a"\],/);
assert.match(mod, /\[end \|-> 2, event \|-> "Write", node \|-> "a", ok \|-> TRUE\]/);
assert.match(mod, /====\n$/);

assert.throws(() => toTlaValue({ "bad-key": 1 }), /not a valid TLA\+ identifier/);

console.log("trace-data-test: ok");
