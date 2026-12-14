## Why

Measured-demand admission and reclaim can overload the tests pool (#964). Wrq needs a way to reduce contention without stopping jobs.

## What Changes

Add opt-in overload freeze and reverse-order unfreeze, with hysteresis, admission protection and frozen-time reporting. CI jobs are never frozen.

## Capabilities

### New Capabilities

- `overload-freeze`: Automatic container freeze control for the tests pool.

## Impact

Host config, ledger, runner controls, attempt records, metrics and job views.
