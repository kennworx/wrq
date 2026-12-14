## Why

[#1357](https://git.pve.local/sergey/wrq/issues/1357) establishes where another forge could plug in without changing how Forgejo jobs run today.

## What Changes

- Define a coordinator interface for waiting-job intake, job provisioning and start, outcome lookup, and cancellation.
- Bind Forgejo as the only production adapter. Make shared lifecycle code use the service binding.
- Keep the existing Forgejo behavior, host config, stored records and runner protocol.

## Capabilities

### New Capabilities

- `forge-adapter`: internal boundary for CI intake and lifecycle operations.

## Impact

Coordinator and runner-service wiring only. No new forge, configuration, migration, or wire field.