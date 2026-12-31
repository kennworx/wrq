## Why

Per-container memory limits let a job's containers collectively exceed its memory quota (#1508).

## What Changes

- Set and verify one kernel memory limit on the attempt's existing CPU quota slice.
- Keep individual container limits and support CPU-only helpers during rollout.

## Impact

- Affected capability: `container-runner`.
- The job host needs an updated host helper to enforce the group limit.
