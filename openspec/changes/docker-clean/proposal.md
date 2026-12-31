## Why

Issue #184, step 2 of #174 (owner decision, 2026-11-16): the Docker host is shared with other tenants, and
what wrq leaves there (`wrq-target-*` volumes piled up to about 65 GB) cannot be removed safely by hand.
Now that everything wrq creates carries the wrq labels (#183), a recipe can remove exactly that.

## What Changes

- `just docker-clean [--dry-run] [--days N]` (`just/scripts/docker-clean.sh`, plan in `just/lib/docker-clean.jq`)
  removes the containers, networks, volumes and images that carry `wrq.managed=true`, are older than N
  days (default 2, by `wrq.created`) and that nothing uses. It lists with the one exact label and then
  checks each object's own labels, since a listing is only a list of candidates and can hold other tenants'
  objects. It never removes the images the pin files name, a running container or anything a remaining
  container uses, nor the runner's state (`wrq.component=runner`, `wrq.persistent=true`). It prints each
  object and the space freed; `--dry-run` removes nothing. It runs on `WRQ_CI_DOCKER_CONTEXT`, as `just ci`.
- Script-level tests with a fake Docker client: `crates/wrq-cli/tests/docker_clean.rs`.

## Capabilities

### Modified Capabilities
- `ci-runs`: the cleanup recipe for what wrq leaves on the Docker host.

## Impact

`justfile`, `just/scripts/docker-clean.sh`, `just/lib/docker-clean.jq`, `just/README.md`,
`crates/wrq-cli/tests/docker_clean.rs`.

## Non-goals

Running it on the job host (the owner's by-hand `just docker-clean --dry-run` first), and any object without the
wrq labels.
