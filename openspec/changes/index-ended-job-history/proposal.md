## Why

The first typed-tables step (#1618) prepares ended-job history for indexed reads without changing the responses or the live ledger. In the synthetic measurement, reading and decoding 100,000 ended records alone took 18.25 seconds.

## What Changes

- Add typed list fields and indexes to `ended_jobs` in ledger schema 9.
- Backfill the fields after opening the ledger, in bounded batches. Keep every existing payload intact.
- Leave the current load, save, list, detail and Stats paths in place until their own steps.

## Capabilities

### Modified Capabilities

- `ledger`: the shape, compatibility and backfill rules for ended jobs.

## Impact

The existing schema-raising deployment and fallback rules apply. No wire changes.
