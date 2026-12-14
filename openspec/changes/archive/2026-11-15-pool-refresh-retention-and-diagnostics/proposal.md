# Proposal

## Why

Review found that periodic runner refresh can restore a cancelled paused job, old checkpoint snapshots can remain protected indefinitely, and paused HTTP logs do not expire. Pool host records also hide the actual per-host admission obstacle, making it hard to tell why a job is waiting.

## What Changes

- Refresh finalized snapshots without settling or changing the coordinator's final job state.
- Send each runner durable current attempt and checkpoint references so it can preserve pending snapshots and prune retired checkpoints and input archives.
- Refresh paused log snapshots for runner-side expiration while retaining their paused outcome and checkpoint.
- Report host-specific pin, platform, kind, availability, and capacity obstacles in the pool API.
- Link the coordinator README to the pool operator instructions.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `host-pool`: Preserve active/current checkpoint inputs, expire paused snapshots without state changes, and retire obsolete checkpoint references.
- `coordinator-api`: Report actual waiting obstacles per host and expose explicit expiration for paused logs.

## Impact

Affected code is the pool coordinator and HTTP host view, the runner retention protocol, their tests, the pool operator and coordinator README, and the host-pool and coordinator-api specifications. No external dependency changes.
