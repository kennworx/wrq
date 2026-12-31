## Why

Issue #49 records Podman's finished containers briefly reporting `stopped` before `exited`.
The runner currently misclassifies that completed attempt as an interrupted start.

## What Changes

- Accept `stopped` only when non-running with valid start and finish timestamps, finish after start.
- Preserve existing exit-code, OOM, timeout and saved stop-reason precedence.
- Test inspect data without Docker or access to the job host.

## Capabilities

### Modified Capabilities
- `container-runner`: recognize Podman's completed `stopped` state.

## Impact

Runner inspect decoding and pure settlement tests. No runtime or dependency changes.
