## Why

A host may serve several forges. #1547 requires named settings and CI intake isolated by name.

## What Changes

- Replace the singular Forgejo host TOML section with named tables and validate each table by kind.
- Poll named forges independently and keep the originating forge with each CI job.

## Capabilities

### Modified Capabilities

- `host-config`: named forge tables and hard-cut diagnostics.
- `forgejo-poller`: isolated intake, metadata, outcome lookup and admission history.
