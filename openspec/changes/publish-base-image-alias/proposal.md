## Why

Forgejo workflows need a stable local base image reference before any step runs (#1127).

## What Changes

- Publish a host-local owner-labelled alias after a new declared base image build.
- Leave manual and other projects' aliases unchanged and warn in the build log.

## Capabilities

### Modified Capabilities

- `container-runner`: publish an owned alias for a declared base image.
