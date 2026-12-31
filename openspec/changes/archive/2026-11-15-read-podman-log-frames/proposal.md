## Why

Issue #51 records a fatal invalid-frame error on the job host: Podman emits RFC3339 timestamps with
seconds and a numeric offset, while the reader assumes Docker's fixed nanosecond UTC prefix.
The coordinator exits and leaves the attempt Running.

## What Changes

- Keep raw responses from capped, labelled Podman probes as regression fixtures.
- Decode a bounded RFC3339 prefix within each frame, preserving streams and job payload.
- Save log collection faults as the attempt's error outcome and diagnostic, then clean up.

## Capabilities

### Modified Capabilities
- `container-runner`: accept Podman's framed timestamps and contain corrupt log failures.

## Impact

Only log decoding and its lifecycle error handling change. No new runtime tools, deployment,
TTY support, API shape or persistent-state shape changes.
