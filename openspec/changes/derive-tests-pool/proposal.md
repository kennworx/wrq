## Why

The tests pool repeated the general CPU list and exposed a mode that the job host does not use. #1548 makes the hard-quota pool standard.

## What Changes

- Derive the always-on tests pool from `[cpus] general`; refuse `[pools.tests]`.
- Keep saved admissions and the API shape compatible in this step. #1553 handles their cleanup separately.

## Capabilities

### Modified Capabilities

- `host-config`: derive the tests pool without a duplicate declaration.

## Impact

Existing operator files must remove the table when the Manager deploys the matching build.
