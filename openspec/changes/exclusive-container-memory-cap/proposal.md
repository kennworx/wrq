## Why

A memory-heavy container job on exclusive CPU ids cannot use the otherwise available memory because it shares the same cap as jobs in the tests pool (#1122).

## What Changes

- Add an optional host memory cap for container jobs on exclusive CPU ids. Leave the tests and lent pools on the existing cap and keep the usable-memory check.
- Name the applicable cap in status and on the job pages.

## Capabilities

### New Capabilities

- `exclusive-container-memory-cap`: Host configuration, admission and status for the exclusive-CPU cap.

### Modified Capabilities

None.

## Impact

Host config, ledger admission and container job status. Existing configs need no changes.
