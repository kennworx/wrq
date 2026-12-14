## Why

A live runner switch keeps the PID. Polling its executable can miss a target that exits between polls, and PID and version alone do not distinguish a return to a previously used version.

## What Changes

- Attribute live execs through an atomically published handover record and match startup reports to its identity.
- Refuse volume layouts that resolve outside their version directory.
- Refuse legacy live reload targets before draining; retain compatible legacy versions for boot and fallback.

## Capabilities

### Modified Capabilities

- `runner-deployment`: cooperative live reload, fallback attribution and version layout checks.

## Impact

Runner launcher, reload compatibility check, startup reports and operator guide (#1244, part of #1231).
