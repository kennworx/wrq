## Why

The internal typed exec-list candidate loses the retained run identity and timing carried by `Job.run` (#1833, part of #1684 and #1618).

## What Changes

- Preserve the saved record's presence, ID, start and pause times, and spec and config hashes in ledger schema 18.
- Backfill in bounded batches without changing earlier readiness. Reconstruct those facts only in the internal typed candidate; keep resumed time redacted and leave serving and wire formats unchanged.

## Capabilities

### Modified Capabilities

- `ledger`: Exact retained run facts for the internal typed exec-list candidate.
