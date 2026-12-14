## Why

An unconfirmed start can keep declaring CPUs indefinitely, leaving an idle tests pool unable to grant an otherwise eligible job (#1692).

## What Changes

- Cap each shared-pool ramp at the deadline measured from its ledger grant, including starts without receipts.

## Capabilities

### Modified Capabilities

- `load-overbooking`: Bound the startup charge without changing load-based admission.
