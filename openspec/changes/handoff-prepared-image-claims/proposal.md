## Why

The runner must retain each prepared image claim until its own attempt no longer needs the image (#1247).

## What Changes

Issue and verify optional prepared image claims in the runner, persist evidence of Compose create settlement, and release the exact token after project cleanup. Existing callers without tokens continue to work. Removal remains disabled.

## Capabilities

### Modified Capabilities

- `container-runner`: runner-side handoff and recovery of prepared image claims.
