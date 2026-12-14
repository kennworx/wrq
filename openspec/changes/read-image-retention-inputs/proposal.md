## Why

Build-time image observations are now durable. Retention needs a reader and a bounded way to discard rows for absent images before it can apply a new policy safely.

## What Changes

- Load the latest sampled base use by immutable ID and receipt-backed IDs for explicitly confirmed finished jobs.
- Prune old rows for images absent from the scheduled inventory, without changing which images the sweep deletes.

## Capabilities

### Modified Capabilities

- `image-retention`: prepare retention inputs and bound stale-row maintenance.

## Impact

Runner-local SQLite state only. This is C2a of #1759. Queue-use interlocking (#1799) and policy activation follow separately.
