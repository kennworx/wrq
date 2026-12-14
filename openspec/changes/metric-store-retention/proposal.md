## Why

The metric store needs bounded retention while keeping useful historical CPU and memory measurements.

## What Changes

- Keep raw readings for 14 days and minute rollups for 365 days, configurable on the coordinator host.
- Atomically roll up complete minutes before pruning, and expose whole overlapping minute rollups separately from raw samples.

## Capabilities

### Modified Capabilities

- `container-samples`: retention and rollup queries.

## Impact

Coordinator metric storage and host configuration.
