## Why

Pool management needs a forge-neutral boundary to control and sample CI containers, without taking over the forge runner's job execution.

## What Changes

- Add a CI container control interface and a Forgejo one-job implementation using the existing wrq labels and sampler.
- Keep Forgejo cleanup's separate discovery unchanged. Pool admission, initial options, identity keys and overload policy are later steps of #962.

## Capabilities

### New Capabilities
- `ci-container-control`: Label-based CI container discovery, control and sampling.

### Modified Capabilities

## Impact

The runner gains a control boundary; existing CI jobs and cleanup retain their behavior until a later pool-control step calls it.
