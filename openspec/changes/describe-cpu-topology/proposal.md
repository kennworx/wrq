## Why

The ledger currently has no description of physical CPU topology. A pure topology model is the first step towards topology-aware admission.

## What changes

- Parse CPU topology facts and allow a validated host-config override.
- Expose the override in the existing host-config contract.
- Discover topology at runner startup and report it to the coordinator.
- Expose CPU kinds, siblings and source in the hosts record and `wrq hosts`.
- Apply topology-aware host and per-job policies to exclusive container home CPUs and lending.

## Capabilities

### Modified capabilities

- `host-config`: accept an explicit CPU topology override.
- `host-pool`: report runner-discovered topology in the host record.

## Impact

Core host config and the config HTTP contract gain topology data; the runner reports it in `runner-info`. Exclusive container admission and lending use the per-job host policy when topology is known.
