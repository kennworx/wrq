## Why

On a busy host, serial Docker checks of running jobs can make a version switch take several minutes, with no indication that recovery is moving. This is part 3 of #1231 (#1234).

## What Changes

- Check running attempts concurrently within a configurable host bound, defaulting to eight.
- Count the checks as they complete and expose checked and total counts during recovery.
- Keep the serial order of results, existing handling of failed checks, and the admission hold during recovery.

## Capabilities

### Modified Capabilities

- `container-runner`: Bounded parallel startup checks and recovery progress.

## Impact

The host config accepts `recovery_parallelism`. The client status and list responses accept an optional `recovery_checked` field; older clients and runners can still talk to one another. The local service exposes checked and total counts for the startup reconcile step in #1232.
