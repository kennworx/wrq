## Why

The internal typed exec-list candidate drops retained checkpoint and recovery facts (#1838, part of #1684 and #1618). The computed `checkpoint_workers` is not a substitute for a retained checkpoint.

## What Changes

- Preserve checkpoint presence, attempt, recovery CPU count and fingerprint, and checkpoint byte count in ledger schema 19.
- Backfill in bounded batches and reconstruct these facts only in the internal candidate. Keep computed `checkpoint_workers`, serving lists and wire formats unchanged.

## Capabilities

### Modified Capabilities

- `ledger`: Exact retained checkpoint facts for the internal typed exec-list candidate.
