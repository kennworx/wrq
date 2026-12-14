## Why

Issue #123 reports Docker and Podman stats calls racing containers that have just stopped or disappeared. A failed inspection of a removed sampled container must not turn the attempt observation into a failure.

## What Changes

- Inspect sampled containers after any stats failure.
- Keep the prior sample when inspection confirms a stopped or missing container; preserve the stats diagnostic for other faults.

## Capabilities

### Modified Capabilities
- `container-runner`: define stats failure handling from inspected container state.

## Impact

Runner sampling, its regression tests, and container-runner behavior specification.

## Non-goals

Change outcomes, exit codes, or retry behavior.
