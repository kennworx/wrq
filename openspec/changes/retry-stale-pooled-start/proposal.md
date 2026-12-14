## Why

An ordinary pooled container job can lose a prepared Compose build image between readiness and start (#1694). The legacy pooled start can persist an attempt before discovering the loss, turning it into a terminal error.

## What Changes

- Check the ordinary prepared image claim before the attempt is saved.
- Requeue only on a matching one-shot refusal, with up to three re-preparations.
- Leave claimed dispatch, declared base images and placement leases unchanged.

## Capabilities

### Modified Capabilities

- `container-runner`: retry proven stale prepared starts in the pool.

## Impact

The opt-in is optional on the runner interface. An older runner that does not return the proof retains its existing behavior.
