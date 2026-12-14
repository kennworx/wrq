## Why

Tests-pool staging can block large container jobs even when the lent pool is idle (#1338).

## What Changes

Start eligible large jobs directly on the lent CPUs, fence reclaim until create settlement, and show both pools in waiting reasons. CI admission is unchanged.

## Capabilities

### New Capabilities

- `direct-lent-start`: Load-aware starts on lent CPUs for large container jobs.

## Impact

The single-host ledger and Compose start path change.
