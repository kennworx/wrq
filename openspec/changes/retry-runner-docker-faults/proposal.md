## Why

A Docker object disappearing during a sweep or an engine call timing out should not restart the runner service (#1252).

## What Changes

- Treat a Docker-confirmed missing object as already gone during observation and cleanup.
- Retry service-level Docker failures during recovery and maintenance with bounded back-off, reporting the last error if failures persist for ten minutes.

## Capabilities

### Modified Capabilities

- `container-runner`: recovery and maintenance tolerate transient Docker failures.

## Impact

Combined coordinator/runner and host-local runner services; no config or wire changes.
