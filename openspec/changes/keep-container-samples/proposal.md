## Why

The runner reads container cgroups every second, but no per-container samples are kept. The measured-use decision in #954 needs durable samples before later consumers can use them.

## What Changes

- Keep CPU, memory and throttled-time samples for each job container every five seconds in a separate metric store.
- Batch writes and retain the last observed cumulative CPU reading when an attempt settles.
- Provide a range query by container identity; leave rollups and pruning to the retention step.

## Capabilities

### New Capabilities

- `container-samples`: durable per-container resource samples and final observed cumulative CPU.

## Impact

Runner cgroup sampling and settlement, coordinator storage and the runner-to-coordinator interface. Retention and rollups follow in a separate step.
