## Why

A shared image build on Podman 5.4.2 can outlive its client. #1537 exposes the engine-side proof from !1535 without enabling containment for ordinary builds.

## What Changes

- Discover and stop builds through one explicit coordinator exec target and selected host.
- Opt in only on an isolated canary runner; report proof and cleanup separately.
- Document activation, rollback and recovery. The Manager performs live verification under #1130.

## Capabilities

### Modified Capabilities

- `container-runner`: operator stop of a contained shared image build.

## Impact

CLI, coordinator and runner. No HTTP mutation, host config key, timer, image deletion or job cancellation.
