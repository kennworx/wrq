# `wrq` Patterns & Recipes for TLA+ Model Improvement

Concrete commands for `wrq`'s `just/tla/` helpers and `wrq tla` CLI.

## 1. Ad-Hoc Scratch Checks (`wrq tla check` / `just tla-audit`)

Run a single `<Spec.tla>` + `<Check.cfg>` pair in `tmp/specular/<target>/` directly with no `.wrq.toml`:

```bash
# Direct wrq with structured JSON summary:
wrq tla check tmp/specular/<target>/Audit.tla tmp/specular/<target>/Audit_hunt.cfg --wait --summary --json

# Or via just tla-audit (saves full --replay log under tmp/specular/<target>/logs/):
just tla-audit tmp/specular/<target>/Audit.tla tmp/specular/<target>/Audit_hunt.cfg
just tla-audit tmp/specular/<target>/Audit.tla tmp/specular/<target>/Audit_live.cfg --engine tlc --size medium --no-cache
```

Or run a scratch directory that has a `.wrq.toml`:

```bash
just tla-audit tmp/specular/<target>
just tla-audit tmp/specular/<target> Audit_hunt.cfg Audit_reach.cfg
```

Exit codes from `wrq`:
- `0` — passed (including expected `must fail` violations)
- `1` — unexpected property/invariant violation
- `2` — CLI / declaration / engine-compatibility error
- `65` — TLA+ parse or semantic error (uncached)
- `75` — paused at cap (resumable via `wrq tla resume`)

## 2. Typed Simulation, `-continue`, and Coverage (TLC)

In a `.wrq.toml` (requires `engine = "tlc"`; `tlx` fails fast with `exit 2`):

```toml
[jobs.hunt]
kind = "tla"
spec = "MySpec"
cfgs = [
  { name = "Hunt_sim.cfg", size = "small", engine = "tlc", simulate = { depth = 100, num = 1000000, seed = 42 } },
  { name = "Hunt_cov.cfg", size = "small", engine = "tlc", continue_on_error = true, coverage = 1 },
]
```

## 3. Native NDJSON Trace Validation on `wrq`

`wrq` uploads `extra_files` into `/job/model` and runs TLC with `cwd = /job/model`, so `CommunityModules` `ndJsonDeserialize` + `IOEnv.JSON` work natively with relative paths:

```bash
wrq tla check tmp/specular/<target>/Trace.tla tmp/specular/<target>/Trace.cfg \
  --engine tlc --extra-file traces/t1.ndjson --env JSON=traces/t1.ndjson --wait --summary --json
```

(For ultra-fast `tlx` trace replay without `Json`/`IOUtils`, `just tla-trace-data trace.ndjson TraceData.tla` converts `.ndjson` into a TLA+ sequence module.)

## 4. Inspecting Counterexamples & Stats

- **Native `wrq` JSON summary & trace**:
  ```bash
  wrq wait --summary --json <job-id>
  wrq tla trace <job-id> --json
  wrq tla runs --configuration PlacementLease.cfg placement-lease --json | jq '.runs[0]'
  ```
- **State diffing & variable tracking (`just tla-trace`)**:
  ```bash
  just tla-trace tmp/specular/<target>/logs/Audit_hunt.log --diff -2 -1
  just tla-trace tmp/specular/<target>/logs/Audit_hunt.log --track mgrPhase
  just tla-trace tmp/specular/<target>/logs/Audit_hunt.log --state last
  ```

## 5. Self-Testing Helpers

```bash
just tla-tools-test
```
