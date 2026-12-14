## Why

A model's CPU hold can outlive a coordinator restart even when no start request reached the runner (#1479).

## What changes

Bind model starts to capable runners and release ambiguous reservations only on exact non-start or cleanup proof.

## Capabilities

### Modified Capabilities

- `host-pool`: Recover an ambiguous model dispatch with an attempt-bound runner report.

## Impact

Pool admission, runner RPC, and host-loss recovery. Legacy starts continue to work.
