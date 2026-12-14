## Why

Concurrent model checks from an identical job tree can overwrite the generated Compose file before another start finishes reading it (#1113).

## What Changes

- Put generated TLA and Quint Compose files in their attempt directories. Keep the shared job tree as Compose's project directory and leave declared container Compose files unchanged.

## Capabilities

### Modified Capabilities

- `tla-execution`: Isolate generated Compose files for TLA and Quint attempts.

## Impact

Coordinator model starts and runner attempt storage; no job file or wire format changes.
