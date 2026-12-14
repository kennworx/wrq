## Why

Review of !36 found that `docker logs --timestamps` flattens continuation-message timestamps into
lines over 16 KiB, changing job output. Issue #31 requires faithful stdout/stderr retention.

## What Changes

Read the framed Docker logs response through the existing daemon connection. Remove each frame's
timestamp before joining continuation payloads into a logical line. Preserve job-printed timestamps
and the existing bounded buffers, stream separation and replay positions.

## Capabilities

### Modified Capabilities
- `container-runner`: preserve payload across daemon message boundaries.

## Impact

Only log collection changes. No new dependency or runtime tool. Add a Docker regression with
40,000-byte stdout and 50,000-byte stderr lines, plus pure frame/header decoding checks.
