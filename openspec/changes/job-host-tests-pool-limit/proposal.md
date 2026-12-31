## Why

Issue #959 prepares the job host's tests pool as the CPU ceiling for later admission by measured demand and records the pre-change baseline.

## What Changes

- Configure the job-host example's tests pool in `limit` mode over the general CPUs, ids 16–31.
- Keep the per-container quota, including a sidecar's own quota: later admission by measured demand will count all containers' use. Admission currently counts a job's declaration once.
- Document the baseline and its available spans; the Manager applies the live config separately.

## Capabilities

### Modified Capabilities

- `host-config`: the job-host example uses a limit-mode tests pool.

## Impact

The example host config, its regression test and operator documentation; no runner or ledger behaviour changes.
