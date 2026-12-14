## Why

A scheduled image sweep must not delete a shared build image just as a queued job registers its build key. It must also leave foreign tags alone and not hold up unrelated image preparation (#1755).

## What Changes

- Fence build-key registration and alias lookup/publication against the existing per-ID sweep reservation.
- Require the runner's own content-keyed tag before treating a tagged job image as a scheduled sweep candidate.

This step does not expand dangling eligibility, change one-time cleanup or teardown predicates, or add new reporting fields.
