## Why

Issue #959 prepares pve's tests pool as the CPU ceiling for later admission by measured demand and records the pre-change baseline.

## What Changes

- Configure the pve example's tests pool in `limit` mode over the general CPUs, ids 16–31.
- Keep the per-container quota, including a sidecar's own quota: later admission by measured demand will count all containers' use. Admission currently counts a job's declaration once.
- Document the baseline and its available spans; the Manager applies the live config separately.

## Capabilities

### Modified Capabilities

- `host-config`: the pve example uses a limit-mode tests pool.

## Impact

The example host config, its regression test and pve operator documentation; no runner or ledger behaviour changes.
