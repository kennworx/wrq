## Why

The runner needs to build an exact repository revision through its own queue and record the outcome before it can offer to switch versions.

## What Changes

- Part 1a (#1171) adds the candidate build job and durable version history.
- Part 1b (#1173) will submit and reconcile the build off the coordinator loop and publish the candidate without making it eligible to run.

## Capabilities

### New Capabilities

- `runner-self-update-build`: build and record a runner version before applying it.

## Impact

The wrq job file, the operator deploy script, and the coordinator's SQLite ledger.
