## Why

Issue #84's privileged Compose case needs explicit consent from both the job file and
the host operator. The Coordinator assigned this rule as step 1, before the example
project and Docker-backed proof in a later Round.

## What Changes

- Accept `privileged = true` for the named job service and individual sidecars.
- Add host `allow_privileged`, false by default and in the job-host example.
- Refuse submission when a started Compose service is privileged without either
  consent, following `extends` and identifying the missing consent in one line.
- Show accepted privileged services in text and JSON status; preserve resource limits.
- Document that privileged containers can step outside CPU and memory limits.

## Capabilities

### New Capabilities

### Modified Capabilities

- `job-file`: per-service privilege declarations.
- `host-config`: explicit host consent, off by default.
- `client`: submission validation and privileged status.

## Impact

Touches the pure Compose reader, job and host declarations, coordinator submission,
CLI status and their unit tests. The database example and Docker execution are step 2.
