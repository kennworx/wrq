## Why

Ended detail and other id lookups need the full durable job record. Reading it by key separates those consumers from the in-memory history that a later change will stop loading.

## What Changes

- Look up a durable ended record by id for job detail, logs, attempt history, model resubmission and retention refresh.
- Preserve the previous detail response, including when the job's typed summary is pending.
- Keep list and Stats reads, the ledger schema, startup and saves unchanged.

## Capabilities

### Modified Capabilities

- `ledger`: keyed reads of full ended records.

## Impact

No wire or schema change.
