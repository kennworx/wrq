## Why

A runner cannot protect prepared images from another runner's eviction if both use the same global tag (#1247).

## What Changes

Scope prepared Compose build tags to the runner instance while retaining build-key sharing within it. Do not change declared base images or remove legacy global tags.

## Capabilities

### Modified Capabilities

- `container-runner`: prepared Compose image identity.

## Impact

Runners on the same engine build independently. Existing attempts keep their containers and images.