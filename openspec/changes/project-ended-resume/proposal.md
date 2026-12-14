## Why

The internal typed exec-list candidate loses a retained resume's size and mistakes an empty resume record for an absent one (#1843, part of #1684 and #1618).

## What Changes

- Preserve retained resume presence and size in ledger schema 20, reusing the existing typed timeout and memory.
- Backfill in bounded batches and reconstruct these facts only in the internal candidate. Keep resume behavior, serving lists and wire formats unchanged.

## Capabilities

### Modified Capabilities

- `ledger`: Exact retained resume options for the internal typed exec-list candidate.
