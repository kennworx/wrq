## Why

Issue #173 (owner decision, 2026-11-16): `just ci` kept its own copies of the Docker host's cargo
registry and sccache (2.6 GB beside the originals) and a never-removed `wrq-target-<checksum>`
volume per checkout (about 30 of them, 65 to 70 GB on the job host).

## What Changes

- `docker.compose/ci.yml` and `just/scripts/ci-run.sh` use the host's existing `cargo-registry` and
  `sccache` volumes: created by name if missing, never relabelled, resized or removed. The sccache cap
  stays `40G`, the cap another tenant's CI sets on the same cache.
- Cargo's target directory is the container's own layer, removed with the container. The
  `wrq-target-*` volume, its `CI_CHECKOUT` suffix and the lock that serialized runs of one checkout
  are gone, so two runs of one checkout may overlap.
- A script-level test (`just/tests/ci-volume-test.sh`) checks that a run leaves no volume but the two shared ones.

## Capabilities

### Modified Capabilities
- `ci-runs`: a run keeps no volume of its own.

## Impact

`docker.compose/ci.yml`, `just/scripts/ci-run.sh`, `just/scripts/ci-entry.sh`, `.wrq.toml`, tests, `just/README.md`.

## Non-goals

Removing `wrq-cargo-registry` and `wrq-sccache` on the job host (the owner does it by hand after the merge), and
the repository of the other tenant.
