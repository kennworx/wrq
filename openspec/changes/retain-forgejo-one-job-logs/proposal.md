## Why

Forgejo can remove a task container between wrq's inspection and log read, leaving a misleading HTTP 404 note on a passed CI job (#1192).

## What Changes

- Capture the one-job container's log, not Docker logs of Forgejo-owned task containers. Complete workflow output remains on Forgejo.
- Explain a missing container in the log capture diagnostic without changing the attempt outcome.

## Capabilities

### Modified Capabilities

- `forgejo-ci-cleanup`: Define the log capture boundary before cleanup.
