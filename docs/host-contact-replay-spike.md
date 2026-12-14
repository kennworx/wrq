# Host-contact replay spike

> Snapshot: the Quint pin has since moved to upstream `informalsystems/quint` `v0.35.0` plus `docker.compose/quint-emit-dir.patch`; the fork revision below is the one this spike used.

**Recommendation:** Use plain ITF replay for the first model-based tests in wrq. Generate a small, reviewed set of traces with pinned tools and replay them in Rust without launching Quint in the gate. Regenerate explicitly when the model or generator pin changes. Prefer explicit action names and inputs in model state for long-lived fixtures rather than relying on Quint's `mbt::*` metadata. Reject empty or malformed traces and report the frame, input, expected observation and actual observation on failure.

Use model-based tests for pure state machines where the order of events changes the answer and an independently useful model can supply expected states **and** effects (for example, host loss and recovery, or reservation ownership across delayed replies). Use property tests for broad input ranges and rules with direct assertions (for example, placement never double-reserves a CPU, monotonicity and integer boundary cases). Keep focused tests of boundary behavior even with replay: a fixture only checks the histories it contains. Revisit `quint-connect` if live sampling across many nondeterministic histories becomes worth the runtime and tool dependency.

## What ran

A 41-line Quint model used absolute deadlines from the last answer: silence at 30 s, down another 120 s later, and lost grace at 600 s after silence. One deterministic simulation (initial state plus 11 inputs) covered the silence boundary, return from silent, a late tick emitting silent then down in one step, return from down on the grace deadline before an expiry tick, expiry on a tick at the exact deadline, and a return after expiry that did not revive the job.

Both paths fed the model's `(answered, now_ms)` inputs through the real `HostContact::step` and `job_contact` exported by `wrq-core`. The same Rust helper projected the host state, silence timestamp, ordered host changes, job contact state and job action for comparison at each frame. This models the pure functions as composed for the spike, not coordinator polling, settlement I/O, non-default policies, backward time or saturating arithmetic. It is not exhaustive verification.

| Path | Code specific to the path (in addition to the shared Rust helper) | Nextest time per test |
| --- | --- | --- |
| `quint-connect` | 33 Rust lines: `State::from_driver`, `Driver::config` selecting `observation`, `Driver::step` dispatching `init` and `advance` with `switch!`, and `#[quint_run]` to generate and check the trace. `switch!` also needed a direct `anyhow` dependency. | 0.441–0.480 s, including trace generation |
| Plain `itf` | 41 Rust lines: deserialize `Frame` and the optional input in `mbt::nondetPicks`, read the file with `itf::trace_from_str`, require 12 frames, dispatch each input and compare the observation. Generation was a separate command. | 0.003–0.008 s from fixture; generation separately took 0.526–1.925 s wall time |

Timing ranges are three serial warm runs on Linux x86-64, excluding compilation, tool installation and nextest startup. Plain replay is cheap because it reuses the fixture, not because it generates traces faster. `quint-connect` handles generation, action decoding and state diffs, but needs Quint and the evaluator at test time and couples replay to their trace metadata. Plain replay puts decoding and diagnostics in our hands and separates regeneration from the gate.

## Disagreement check

Both tests passed on `wrq-core` at `039117f13eb7b8bafdc455527e7b09201717e64b`. In a scratch copy, changing `job_contact`'s grace comparison from `>=` to `>` made both tests fail at frame 8: a tick at `1,290,001 ms` is exactly `600,000 ms` after silence at `690,001 ms`. The model expected `HostLost` / `EndHostLost`; the mutated code kept `LostContact` / `Keep`. Plain replay printed the frame, input and both observations; `quint-connect` printed the seed and, with build-time `QUINT_VERBOSE=1`, the step and a state diff. Switching back to unchanged `wrq-core` restored both passes.

## Pins and generation

- Quint fork `martynovs/quint`, revision `a5e35a7d1aa52bec3dc013eddbddbcef70d86d77` (CLI `0.33.1`, installed with `npm ci`), from [`just/deps/quint.rev`](../just/deps/quint.rev). The fork's default Rust evaluator was `v0.7.1`.
- Apalache `0.62.4` is the existing [`just/deps/apalache.version`](../just/deps/apalache.version) pin, with [`apalache.sha256`](../just/deps/apalache.sha256). Neither path started Apalache: both used simulation, so this does not establish compatibility with Apalache-produced ITF.
- Rust `1.99.1`, `quint-connect = "=0.1.2"` (and macros `0.1.2`), `itf = "=0.4.0"`, nextest `0.9.152`, Node `26.13.0`.

## Build and replay transcript

`quint-connect` 0.1.2 reads `QUINT_SEED` and `QUINT_VERBOSE` with `option_env!` when Cargo compiles the dependency. Setting them only when running an already-built test binary has no effect. Each `cargo nextest run` below handled both compilation and execution; the mutation log shows `Compiling quint-connect v0.1.2` with verbosity enabled.

Commands from the scratch crate, with the pinned fork's `quint` on `PATH` and `QUINT_HOME` inside `tmp/`:

```sh
quint run contact.qnt --seed 42 --max-samples 1 --max-steps 11 --n-traces 1 --mbt --out-itf=contact.itf.json --verbosity 0
export QUINT_SEED=42
cargo nextest run --locked --no-fail-fast
# Point the scratch manifest's wrq-core dependency at the mutated copy.
QUINT_VERBOSE=1 cargo nextest run --offline --no-fail-fast
# Restore the original path dependency, leaving QUINT_VERBOSE unset.
cargo nextest run --offline --locked --no-fail-fast
```

Selected output (timing columns and intervening lines omitted):

```text
Baseline:
PASS contact-spike::replay plain::replay_plain
PASS contact-spike::replay connect::replay_connect

Mutation:
FAIL contact-spike::replay plain::replay_plain
assertion `left == right` failed: frame 8, advance Some((false, 1290001))
  left: Observation { host: "down", since: 690001, job: "lost", changes: [], effect: "end" }
 right: Observation { host: "down", since: 690001, job: "lost contact", changes: [], effect: "keep" }
FAIL contact-spike::replay connect::replay_connect
Generating 1 traces using `42` as random seed...
[Step 8]
Action taken: advance
+ input: (false, 1290001)
Specification and implementation states diverge
--- specification
+++ implementation
- job: "lost",
+ job: "lost contact",
- effect: "end",
+ effect: "keep",
State invariant failed

Restored:
PASS contact-spike::replay plain::replay_plain
PASS contact-spike::replay connect::replay_connect
```

The model, code, trace and mutation stayed in `tmp/` and were removed after the spike. This report does not add a test or change any runtime code or pins.
