---
name: tla-model-improve
description: Code-first TLA+ and Quint model auditing, improvement, and bug-hunting workflow for wrq combining Specular's methodology with wrq (tlx/TLC). Use when auditing an existing models/ spec against Rust code, hunting for concurrency/distributed/crash-window bugs, validating execution traces on wrq, or landing verified model improvements.
---

# Model Improvement Workflow (`wrq` + Specular)

Find implementation bugs and close model-vs-code gaps by combining **Specular's code-first modeling and tiered bug confirmation** with **`wrq`'s own `tlx`/TLC queue, Quint simulations, and `just ci` checks**.

Read [wrq-tla-patterns.md](references/wrq-tla-patterns.md) for exact `wrq` commands, scratch `.wrq.toml` templates, and `just tla-*` recipes.

## When to Use

- **BYOM / Model Audit**: An existing `models/<name>/` spec needs to be audited against its Rust implementation for drift, missing crash/interleaving windows, missing `_reach_` witnesses, or unmodeled failure paths.
- **Unmodeled Code / Glue Audit**: A high-risk Rust boundary (async cancellation, non-atomic SQLite/disk writes, container-engine divergence, manager↔runner or manager↔manager recovery glue between modeled state machines) has no model yet.
- **Trace Validation**: You have real execution traces (from unit/integration tests or production logs) and want to check them against a protocol model via `wrq`.

## Workspace & Repo Rules (Non-Negotiable)

- **Keep all scratch work in `tmp/specular/<target>/`** (git-ignored). Never pollute `models/` or edit tracked `.wrq.toml` files during exploration/hunting — `wrq submit -f tmp/specular/<target>/.wrq.toml` and `wrq tla check` work directly from `tmp/`.
- **Run TLA+ checks through `wrq`**, never native local TLC unless specifically debugging traces.
- **Run Linux CI checks via `just ci test '<filterset>'`, `just ci clippy`, and `just ci gate`**.
- **Use `wrq`'s glossary terms** (`mdbook/reference/glossary.md`) — never banned words (`lane`, `worker`, `weight`, `budget`) — when landing anything into `models/`, `crates/`, or `mdbook/`.

---

## Phase 1: Code Analysis & Modeling Brief

Output: `tmp/specular/<target>/modeling-brief.md`

1. **Classify the target**:
   - **Category A (Distributed / Protocol / Persistence)**: manager↔runner RPCs, leases, peer work stealing, multi-step SQLite/file writes, crash-recovery windows, runner state vs container-engine divergence.
   - **Category B (Concurrent / Async / Lock-Free)**: `tokio::select!` cancellation, accept-loop backpressure, wake/park races, per-attempt lock ordering.
2. **Inventory existing coverage (BYOM)**:
   - Read the existing `models/<name>/<name>.qnt`, any `models/<name>/tla/*.tla` twin, `*.cfg`, `RESULTS.md`, and `models/README.md`.
   - List what the existing model explicitly abstracts away (e.g., partial teardown, retries, restart/volume switch, cancellation, clock skew).
3. **Bug Archaeology**:
   - Scan git history on the target files for historical bug fixes (`git log --oneline --grep='fix\|bug\|race\|crash\|deadlock\|stale\|lost\|livelock' -- <paths>`).
   - Group historical and suspected issues into **Scenarios by mechanism** (not by file).
4. **Deep Code Reading (Implementation is Ground Truth)**:
   - Read the target Rust files *completely*, plus callers, callees, SQLite/storage paths, and error/retry paths.
   - Look for: non-atomic persistence with crash windows, split check-then-act paths, dropped/lost replies, stale cached views, missing guards on retry/reconnect, and divergence between the [system design](../../../mdbook/reference/architecture.md#system-design), `models/`, and what the code actually executes.
   - Re-verify every suspicion against compensating mechanisms before recording it.
5. **Write `modeling-brief.md`**:
   - Target category, scope, and baseline contracts.
   - **Scenarios**: mechanism, exact `file:line` evidence, proposed modeling extension, and invariants/liveness properties.
   - **Fault Model & Assumptions**: which faults are injected and what caller/environment guarantees are assumed.
   - **Defect Ledger**: every suspected defect tagged with verification route `MC` (model-checkable) or `CR` (code-review / direct reproduction).

---

## Phase 2: Code-Faithful Spec & Hunting Configs

Output: `tmp/specular/<target>/` (`<Model>Audit.tla`, `Audit_*.cfg`, `.wrq.toml`, `brief-coverage.md`)

1. **Model the code, not the design doc**:
   - Follow the implementation's actual control flow and split actions at real atomicity/crash/yield boundaries (e.g., separate SQLite writes, `await` points, read-vs-write steps, engine calls).
   - **Annotate every action and guard with `file:line`** pointing to the Rust source.
   - Keep counter-bounded fault-injection actions separate from unbounded reactive actions (message handlers, recovery steps).
2. **Build three kinds of `.cfg` files** (every `.cfg` opens with a `\*` header that `wrq` parses):
   - **Convergence / Safety (`Audit_<mode>.cfg`)**: all structural + safety invariants enabled; header says all invariants must hold.
   - **Hunting (`Audit_hunt_<scenario>.cfg`)**: focused bounds keeping the target Scenario reachable, with **all** safety + structural invariants enabled (never narrow a hunt cfg to only one invariant — unrelated invariants catch unanticipated bugs).
   - **Reachability Witnesses (`Audit_reach_<case>.cfg`)**: `\* must fail Never<Case>` proving the model actually reaches every critical state (crash mid-pass, lost record, deferred teardown, refusal recovery). An invariant without a witness can pass vacuously.
3. **Brief Coverage Self-Audit (`brief-coverage.md`)**:
   - Read the actual `.tla` and `.cfg` files (not from memory) and verify:
     - Every Scenario in `modeling-brief.md` maps to at least one hunting `.cfg`.
     - Every Safety invariant is defined **and enabled** in at least one `.cfg`.
     - Every `MC` item in the Defect Ledger has a `.cfg` whose bounds make its trigger reachable.
     - Every critical mechanism has a `_reach_` witness.

---

## Phase 3: Model Checking & Counterexample Triage via `wrq`

1. **Submit and wait via `wrq tla check` or `just tla-audit`**:
   - For a single ad-hoc spec + cfg pair (no `.wrq.toml` needed):
     ```bash
     wrq tla check tmp/specular/<target>/<Model>Audit.tla tmp/specular/<target>/Audit_hunt_s1.cfg \
       --wait --summary --json
     # Optional: --size medium --engine tlc --no-cache
     ```
   - For a full scratch directory with `.wrq.toml` (including typed `simulate = { depth, num, seed }`, `continue_on_error`, `coverage`):
     ```bash
     just tla-audit tmp/specular/<target>
     ```
   - Exit codes: `0` = passed, `1` = unexpected property violation, `2` = CLI/engine usage error, `64` = invalid `.wrq.toml` field, `65` = uncached TLA+ parse/semantic error, `75` = paused.
   - Use `tlx` by default (`small` → `medium` → `big`); switch to `--engine tlc` for temporal/liveness must-fail configs, simulation, `-continue`/`-coverage`, or `tlx` interpreter stalls.
2. **Inspect counterexamples systematically**:
   ```bash
   wrq wait --summary --json <job_id>
   wrq tla trace <job_id> --json
   # Variable-level diffing & tracking on saved logs:
   just tla-trace tmp/specular/<target>/logs/<cfg>.log --diff -2 -1
   just tla-trace tmp/specular/<target>/logs/<cfg>.log --track <variable>
   ```
   Start from the final violating state, diff consecutive states, and trace backward to the triggering action.
3. **Classify every counterexample against implementation ground truth**:
   - **Case A — Invariant Mismatch**: The state is valid/benign in the real system; revise the invariant and re-run.
   - **Case B — Spec Modeling Error**: The code prevents this transition (missing guard, wrong atomicity boundary, over-permissive fault); fix the spec citing `file:line` and re-run.
   - **Case C — Real Implementation Bug Candidate**: The code genuinely admits this trace and violates a real guarantee. Proceed to Phase 4.
4. **Optional: Trace Validation on `wrq`**:
   - Pass `.ndjson` traces natively via `--extra-file` and `--env` (TLC runs with `cwd = /job/model` so relative paths work directly with `ndJsonDeserialize(IOEnv.JSON)`):
     ```bash
     wrq tla check tmp/specular/<target>/Trace.tla tmp/specular/<target>/Trace.cfg \
       --engine tlc --extra-file trace.ndjson --env JSON=trace.ndjson --wait --summary --json
     ```
   - For `tlx`-native replay without `Json`/`IOUtils`, `just tla-trace-data trace.ndjson TraceData.tla` converts `.ndjson` into a TLA+ sequence module. See [wrq-tla-patterns.md](references/wrq-tla-patterns.md).

---

## Phase 4: Bug Confirmation & Reproduction

Every **Case C** counterexample (and every `NEW` / `PARTIALLY KNOWN` `CR` item from the Defect Ledger) must be confirmed before claiming a bug:

1. **Investigation (evidence first)**:
   - Re-read the exact Rust code path and verify reachability through real public/internal interfaces (no fabricated impossible preconditions).
   - Check for compensating mechanisms (downstream dedup, retry, lease fencing, SQLite constraints) that mask the defect.
   - For system-wide properties (availability, progress, exhaustion), do a **counterfactual fix check**: test a one-line fix in the spec via `wrq` to confirm the property actually holds once the suspected cause is fixed.
2. **Reproduction (mandatory for new bugs)**:
   - Write a minimal failing test in the owning crate's `tests/` directory (using `MockEngine` for runner/manager tests).
   - Execute it via **`just ci test '<filterset>'`**.
   - If the reproduction exposes a model artifact instead of a code bug, classify as `PENDING REPAIR`, fix the spec, and return to Phase 3.
3. **Assign a Tiered Verdict** (settle top-down):
   - **`REPRODUCED`** *(confirmed bug)*: Live harm triggered through a real interface; caller observes wrong outcome or livelock.
   - **`MASKED`** *(finding)*: Real defect, but a proven safeguard/mechanism currently masks the harm (name the mask).
   - **`ENV_LIMITED`** *(finding)*: Real defect with sound production argument, untriggerable in test env (name the limit).
   - **`PENDING REPAIR`** *(MC artifact)*: Unreachable state or benign state flagged; fix spec/invariant/fault model.
   - **`FALSE POSITIVE`** *(not a bug)*: Documented/intended behavior, unread value, or impossible trigger.
   - **`DROPPED`**: Code-review-only finding already reported/fixed.
   - **`NEEDS MORE INFO`**: Last resort after investigation + reproduction attempt.

---

## Phase 5: Landing Improvements into `wrq`

When promoting a refined model, new witnesses, or a bug-fix model change from `tmp/specular/<target>/` into `models/<name>/`:

1. **Follow `models/README.md` conventions**:
   - Quint-first in `models/<name>/<name>.qnt` (`module <name_with_underscores>`, `init`, `step`, `inv_*`, `inv_safety`); reserve hand-written TLA+ twins under `models/<name>/tla/` for fairness/liveness properties Quint cannot express.
   - Declare `model-<name>` with explicit `timeout` in `models/<name>/.wrq.toml`.
   - For TLA+ twins, start every `.cfg` with a `\*` comment (`must fail <Property>` for bug variants and `_reach_` witnesses).
2. **Keep pure protocol logic sans-IO in `wrq-core`**:
   - Mirror the verified decision rules 1-to-1 in `wrq-core` with unit tests, and wire the I/O shell in `wrq-runner` / `wrq-coordinator`.
3. **Regenerate `RESULTS.md` and run verification**:
   - Run `quint test models/<name>/<name>.qnt` (for directed runs) and `just models-results <name>` (or `<name>/tla`) to record verified state counts and SHA-256 stamps.
   - Run `just ci clippy`, `just ci test '<filterset>'`, and `just ci gate` before requesting review.
