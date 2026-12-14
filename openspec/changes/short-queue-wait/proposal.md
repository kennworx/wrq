## Why

At narrow widths the Queue card can hide Expected offscreen. At wide widths, long ledger sentences are clipped and the Job column cannot use its share of the card.

## What Changes

- Give the number column a narrow width and share the remaining card width between Job and Expected.
- Show the elapsed wait and a short cause in Expected, with the full reason in an expandable detail. Show a model's expected length in Job. The API and `wrq status` keep their current text.

## Capabilities

### Modified Capabilities
- `web-queue`: Show a compact wait reason and full-width table in the Queue card.

## Impact

Queue card only. No change to scheduling, API, or CLI.
