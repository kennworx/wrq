## Why

Issue #1488 lets a Forgejo workflow on a foreign image use wrq's installer without deriving from the generic job image.

## What Changes

- Supply the runner version's read-only scripts bind on the filtering socket's tools-enabled creates.
- Document explicit use of the wrapper in independent workflow steps.

## Capabilities

### Modified Capabilities

- `tools-volume`: expose the installer scripts in Forgejo workflow containers that receive the tools volume.

## Impact

Forgejo's container-create request changes; its entrypoints, run shells and tools namespaces do not.
