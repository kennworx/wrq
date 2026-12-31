## Why

Issue #167, step 2 of the dogfood chain (#166, #167, #168): `just ci <recipe>` should be admitted by
wrq's own queue and its CPU and memory ledger instead of the interim per-machine slots
(`WRQ_CI_SLOTS`), so wrq's CI uses the job host's capacity up to the host config and the external project's later migration is a
proof, not a first try.

## What Changes

- `just ci gate`, `just ci test <filterset>` and `just ci clippy` go through `just/scripts/ci-via.sh`, which runs
  `wrq run <recipe> [-- <filterset>]` (the jobs of the root `.wrq.toml`) or the existing `just/scripts/ci-run.sh`.
- `WRQ_CI_VIA` picks: `auto` (default) uses wrq when the client runs and the coordinator answers within
  `WRQ_CI_PROBE_SECS` (default 10), else the script; `script` always the script; `wrq` always wrq and never
  falls back.
- The client is `WRQ_BIN`, else `./tmp/wrq`, else `wrq` on `PATH`; `just/README.md` says how to build it.
- The log, the terminal report, the exit code and the interrupt behaviour (exit 130, the job cancelled) are
  the same on both ways. `just ci image` and `just ci pins` stay on the script.

## Capabilities

### Modified Capabilities
- `ci-runs`: `just ci` runs its recipe as a wrq job when a coordinator answers.

## Impact

`just/scripts/ci-via.sh`, `just/ci.justfile`, `just/tests/ci-via-test.sh` (fake `wrq`, in the checks of the gate),
`just/README.md`, `GLOSSARY.md`. `just/scripts/ci-run.sh` is unchanged and stays as the fallback until the owner
removes it.

## Non-goals

Deploying the coordinator and runner on the job host and the real check (#168). Changing the external repository.
