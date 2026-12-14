## Why

The Stats page's per-name table is too long for an overview. Container jobs with the same name can also come from different source projects and need separate rows.

## What Changes

- Add `overview` to `GET /api/stats`, with one TLA group, one Quint group and container groups keyed by source project and job name.
- Keep `names` for per-name details, and leave the UI to #1116.

## Capabilities

### Modified Capabilities

- `coordinator-api`: expose stats by job group alongside the existing breakdowns.

## Impact

The coordinator's read-side aggregation and generated API contract change. No persisted data changes.
