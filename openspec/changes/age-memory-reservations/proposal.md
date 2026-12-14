## Why

Later small jobs can repeatedly consume newly freed memory before a large job can start (#999).

## What Changes

- Let a host opt in to a bounded memory reservation for an aged job blocked only by memory.
- Show the reserved job and memory figures in held jobs' waiting reasons.

## Capabilities

### Modified Capabilities

- `ledger`: apply an aging exception to skip-ahead.

## Impact

Host configuration and per-host admission, including placement in a pool. Running jobs are unchanged.
