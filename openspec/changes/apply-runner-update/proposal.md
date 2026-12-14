## Why

A staged runner version needs a validated, backed-up handoff to the existing switch (#1168).

## What changes

- Validate both volume versions and require confirmation for a schema change.
- Back up the ledger and hand the checked version to the switch only at a quiet point.
- Leave public apply and rollback unavailable until #1227 adds health checking and recovery.
