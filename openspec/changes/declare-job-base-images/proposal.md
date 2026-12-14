## Why

Projects such as the Veil checker need to share a versioned host-local image instead of paying to rebuild it inside each admitted job. This is #1126, part of #1035.

## What Changes

- Accept named Dockerfile declarations and derive a version from their local inputs.
- Reuse the selected runner's existing build phase, quota and log before admission.
- Start the main Compose service in the versioned image with `tools = false`. The moving alias, prune policy and foreign-image installer are separate changes.

## Capabilities

### Modified Capabilities

- `container-runner`: declare, build and reuse a project's versioned base image.

## Impact

Job-file parser, container submission, image readiness and Compose override.
