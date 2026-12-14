## Why

The combined runner can already check, build and apply a version on request. #1170 adds the opt-in automatic path decided in #1166.

## What Changes

- Add reloadable `[update]` policy settings, off by default.
- Build checked gate-green heads and apply same-schema versions at a quiet moment.
- Keep progress and the failure streak across restarts; show schema waits and failure stops.

## Capabilities

### New Capabilities

- `runner-autoupdate`: scheduled construction and safe application of eligible runner versions.

## Impact

Combined coordinator/runner, runner version build queue and history, update status API and CLI, read-only Host config page, and operator guide.
