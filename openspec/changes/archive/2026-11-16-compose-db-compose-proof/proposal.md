## Why

#84 requires execution evidence for the external project's Compose layout, beyond parsing the copied
fixtures. The privileged consent rules were delivered separately in !115.

## What Changes

- Add an independent example with a built job image and a real PostgreSQL sidecar.
- Exercise nested Compose paths, inheritance, health ordering, entrypoint arguments,
  declared environment, interpolated mounts, limits, outputs and resource cleanup.
- Run ordinary and privileged variants through the CLI, coordinator and runner in
  the gate, including both missing-consent refusals.
- Document adaptation without reading, running or changing the external repository.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `container-runner`: require a runnable database-sidecar example as gate evidence.

## Impact

Example files, tests and documentation only. Tests need a local Docker daemon and
the mirrored PostgreSQL image. Production execution behaviour stays as specified.
