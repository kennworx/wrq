## Why

#1648: a green gate missed the log viewer regression because only the runner image ran the web tests.

## What Changes

- Run a parallel `web` step in the CI gate and name failed UI tests in the compact report.
- Use the same locked web recipe in the gate and runner image, including the production bundle build.

## Capabilities

### Modified Capabilities

- `ci-runs`: the web checks and their report are part of the gate.

## Impact

The gate container installs UI dependencies from the frozen lockfile. It needs no Docker socket. The full runner image build remains separate.
