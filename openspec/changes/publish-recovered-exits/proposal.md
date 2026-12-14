## Why

A container can exit while the coordinator is away. On restart, startup maintenance can finish settling that attempt but leave the job shown as running until the entire sweep and retention pass returns (#1155).

## What Changes

- Publish each cleaned terminal attempt to the coordinator as soon as recovery finds it.
- Keep the startup admission barrier and the existing reconciliation of still-running or missing attempts.

## Capabilities

### Modified Capabilities

- `container-runner`: publish recovered exits without waiting for unrelated startup maintenance.

## Impact

Local coordinator startup, runner maintenance, and fake Docker restart tests. No wire or storage changes.
