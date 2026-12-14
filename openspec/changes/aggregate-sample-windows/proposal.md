## Why

Stats needs sampled resource totals independent of the ended-job ledger's retention limit (#958).

## What Changes

- Add an indexed raw-sample window aggregate by host to the metric store.
- Leave allocation observations and Stats presentation to later steps.

## Capabilities

### Modified Capabilities

- `container-samples`: aggregate raw samples over an inclusive window by host.

## Impact

The coordinator's `SampleStore` interface and SQLite implementation.
