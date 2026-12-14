## Why

Issue #1074 admits pool jobs by CPU usage over elapsed time instead of reserving one CPU figure for an entire attempt.

## What Changes

- Configure optional profile admission and its horizon per host.
- Check running and waiting profiles over that horizon in the tests and lent pools, on local and host-pool admission.

## Capabilities

### Modified Capabilities

- `host-config`: profile switch and horizon.
- `ledger`: profile-based pool fit.

## Impact

Host configuration, its API, the ledger and coordinator admission observations.
