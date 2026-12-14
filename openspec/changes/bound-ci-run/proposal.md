## Why

Issue #148: a `just ci` run whose container had disappeared kept its CI slot for over 52 minutes
because `docker logs --follow` never returned, and with the first-in first-out slot queue a stuck
holder blocks every run behind it.

## What Changes

- `ci-run.sh` polls the container's state beside the log follower and stops the follower once the
  container is no longer running or no longer exists, then goes on to the result, cleanup and slot release.
- A hard time cap, `WRQ_CI_TIMEOUT` (default 3600 seconds), ends a run that outlasts it; the run is
  cleaned up by label and reported `FAILED (timeout)`.

## Capabilities

### Modified Capabilities
- `ci-runs`: a run always ends and frees its slot.

## Impact

`just/scripts/ci-run.sh`, `just/scripts/ci-report.sh`, a stalled-follower test (`just/tests/ci-stall-test.sh`) and `just/README.md`.

## Non-goals

Finding why the pve follower stalled; the poll covers every cause.
