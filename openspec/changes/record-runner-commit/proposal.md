## Why

The update check cannot compare the branch head with image and operator builds that report no commit (#1209, part of #1166).

## What Changes

- Embed the full source SHA in the executable built by `just runner-image` and retain it in the version placed by `just runner-deploy`.
- Keep the shared manifest layout and compatibility facts unchanged.

## Capabilities

### New Capabilities

- `record-runner-commit`: Record executable provenance across operator builds and deploys.

### Modified Capabilities

None.

## Impact

Runner image builds, operator deploys, and runner version reporting and ordering. No state migration or protocol change.
