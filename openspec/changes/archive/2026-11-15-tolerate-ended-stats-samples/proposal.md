## Why

Issue #74 records stats calls racing containers that finish after inspection. An EOF or Podman's
stopped-container cgroup response should not interrupt observation of an attempt.

## What Changes

- Preserve the previous CPU and memory sample when Docker stats ends with EOF, or reports the
  stopped-container cgroup error and a fresh inspection confirms a container stopped.
- Continue to return unrelated Docker errors with their diagnostics.

## Capabilities

### Modified Capabilities
- `container-runner`: specify observation when a stats sample ends during container shutdown.

## Impact

Runner sampling and its regression tests; no outcome or exit-code changes.

## Non-goals

Change settlement precedence, retry jobs, or suppress unrelated Docker errors.
