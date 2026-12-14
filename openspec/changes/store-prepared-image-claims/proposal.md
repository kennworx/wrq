## Why

Prepared Compose images can be shared by jobs on one runner. Guarding their eventual removal requires knowing which readiness replies and starts still rely on an image.

## What Changes

Add a runner-local, durable claim store and a removal gate that remains disabled in production. This is slice 2a of #1247; it does not change admission, teardown or eviction.

## Capabilities

### Modified Capabilities

- `container-runner`: durable claims for prepared Compose images.
