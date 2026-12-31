## Why

The engine's log writer accounts for a measured 18% of system disk writes on the job host (#750), even though wrq already caps its retained log.

## What Changes

- Use bounded per-service engine logs on host tmpfs and clean them up after teardown or during maintenance.
- Keep the engine logs API and fall back to `json-file` when the logging setup is refused.

## Capabilities

### Modified Capabilities

- `container-runner`: use and clean up bounded engine logs on supported hosts.

## Impact

Compose overrides, runner cleanup, and the runner Quadlet. No new host config key, memory reserve, or per-job log byte count in this step.
