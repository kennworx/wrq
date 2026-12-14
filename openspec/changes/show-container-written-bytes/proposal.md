## Why

A job's total written bytes cannot distinguish writes by its main container from writes by a database sidecar. That prevents measuring the sidecar's tmpfs savings (#749, #1541).

## What Changes

- Keep sampled written bytes per named container alongside the existing job total.
- Show the values in job detail for running and ended attempts, in the API and the Resources panel.

## Capabilities

### Modified Capabilities

- `container-runner`: Retain per-container written bytes when sampled, including at settlement.

## Impact

The new attempt and API fields are optional. No host configuration changes.
