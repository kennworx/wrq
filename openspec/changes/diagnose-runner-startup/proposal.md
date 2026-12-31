## Why

When a runner version hangs before loading the ledger, the current logs do not distinguish the startup operations, and the readiness timeout records only the deadline (#1230).

## What Changes

- Log entry into the coordinator's startup steps with monotonic elapsed time.
- Include the last step reached in the live version switch timeout and its failed marker.
- Leave readiness, rollback and the investigation of the hang on the job host unchanged.

## Capabilities

### Modified Capabilities

- `runner-deployment`: startup diagnostics for the coordinator and live version switch.

## Impact

Coordinator stderr and the existing failed marker. No change to the ledger or wire format.
