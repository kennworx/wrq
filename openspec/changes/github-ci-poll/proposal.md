## Why

Step 3 of #1568 (#1570) makes GitHub CI jobs observable before runner registration is designed.

## What Changes

- Add read-only GitHub Actions discovery for explicitly configured repositories and a token file.
- Add `wrq github check` using an existing named GitHub table.
- No background polling, App authentication, host config keys, or runner launch.

## Capabilities

### New Capabilities
- `github-poller`: explicit discovery of queued GitHub Actions jobs.
