## Why

Stats CPU-hours currently omit samples of jobs no longer in the ledger, and recorded allocation figures are not exposed.

## What Changes

- Read windowed CPU-hours and throttling from the metric store and expose windowed host and pool allocation figures and their retained spans.
- Retain allocation records for the raw sample window.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `coordinator-api`: Stats exposes metric-store window figures.
- `container-samples`: allocation records use raw retention.

## Impact

The Stats API and metric-store retention change; the Stats page follows separately.
