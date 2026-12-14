## Why

Admission will need durable per-attempt resource figures computed from container samples.

## What Changes

Calculate and durably store each settled attempt's figures, and retain the final-sample marker. Aggregate queries and presentation follow in separate changes.

## Capabilities

### New Capabilities

- `run-figures`: Calculation and storage of per-attempt resource figures.

### Modified Capabilities

None.

## Impact

The coordinator's sample representation, metric store, settlement and pure calculation.
