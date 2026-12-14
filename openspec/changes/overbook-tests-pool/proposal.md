## Why

Tests jobs often declare more CPUs than they use. Allow more admissions while tests pool load is low, without changing container quotas.

## What Changes

- Use the pool's load and clean CPU history to decide what fits, with a settling interval between overbooked admissions.
- Show pool declarations and settling waits; report cumulative overbooking in Stats.

## Capabilities

### New Capabilities

- `load-overbooking`: Admission beyond the tests pool size under low tests pool load.

### Modified Capabilities

None.
