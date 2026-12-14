## Why

The coordinator needs durable consent before it may rerun a job after losing a fenced placement.

## What Changes

- Accept the optional `rerun_on_loss` declaration for container, TLA and Quint jobs.
- Save the selected job's consent through submission without sending new TOML keys to older services.
- Leave loss handling unchanged; fenced requeue is the next part of #1690.

## Capabilities

### Modified Capabilities

- `client`: submit and save the rerun declaration.

## Impact

The job file, saved job record and optional submission fields. No change to placement, expiry or queue behavior.
