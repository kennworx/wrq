## Why

A combined-service start can leave its Ready image claim behind after refusing a stale preparation. A declared base image can also disappear after readiness without being checked before the attempt is saved.

## What Changes

- Release the matching Ready claim on a failed combined-service start without releasing a Starting claim.
- Include the declared base service when checking prepared image claims before saving an attempt.
- Bound combined-service re-preparation at the same limit as the pool and keep cancellation ahead of retry.

## Capabilities

### Modified Capabilities

- `container-runner`: pre-attempt image checks and settlement of stale preparations.

## Impact

Combined-service and ordinary pooled container starts. No change to the placement lease path or required wire fields.
