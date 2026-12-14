## Why

Issue #183, step 1 of #174 (owner decision, 2026-11-16): on a Docker host shared with other tenants,
nothing wrq created could be told apart from their objects. Everything wrq creates in Docker now carries
the wrq labels (`GLOSSARY.md`, "wrq labels"), so step 2 (#184, `just docker-clean`) can select by label.

## What Changes

- The compose override labels each job resource, and each service's build, with `wrq.managed=true` and
  `wrq.component=job`; the runner stamps `wrq.created` (Unix milliseconds, UTC) on them, builds included.
- The persistent volumes the runner creates carry the same three labels beside their source labels.
- Every image build, volume, network and container that `just/` and `docker/` create carries
  `wrq.managed=true`, a `wrq.component` and `wrq.created`; pinned images also carry `wrq.pin`. The shared
  `cargo-registry` and `sccache` volumes carry none. A script-level test checks this.

## Capabilities

### Modified Capabilities
- `compose-override`: job resources and builds carry the wrq labels.
- `container-runner`: persistent volumes carry the wrq labels.
- `ci-runs`: what CI creates carries the wrq labels, except the shared caches.

## Impact

`crates/wrq-core/src/compose_override.rs`, `crates/wrq-runner/src/runner.rs`, the scripts of `just/`,
`docker.compose/ci.yml`, Docker test fixtures, `GLOSSARY.md`, `just/README.md`.

## Non-goals

Rebuilding images already on the host (they carry the labels from their next build), and removing
labelled objects (#184).
