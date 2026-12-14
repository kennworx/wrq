## Why

The internal typed exec-list candidate loses four scalar facts on the retained ended attempt (#1826, part of #1684 and #1618).

## What Changes

- Store the attempt's frozen flag, runner instance, delivered pause request and OOM reason in ledger schema 17. Do not use the job-level flags in their place.
- Backfill through the existing bounded scan and reconstruct the facts only in the internal typed candidate. Serving, wire formats and other telemetry stay unchanged.

## Capabilities

- Modified: `ledger` — project four retained attempt status facts exactly.

## Impact

The schema change uses the existing backup and rollback procedure.
