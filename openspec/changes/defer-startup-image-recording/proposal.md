## Why

Serial image inspection can delay startup on hosts with large inventories (#1245, part of #1230).

## What Changes

- Inspect inventory in bounded groups without losing metadata or vanishing-object handling.
- Record configured images after readiness and expose the recording's elapsed time separately from readiness.

## Capabilities

### Modified Capabilities

- `runner-deployment`: defer configured image recording until the service is up.

## Impact

Runner Docker inventories, combined service startup, and `wrq version --runner` diagnostics. No change to retention's fail-closed requirement.
