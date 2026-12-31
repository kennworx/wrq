## Why

#438: An external project and wrq each keep a hand-built CI image, and a third copy is set up by hand on the Mac and the agent machines. The external project decided (its issue 1426, ADR-0108) to provision every tool from one `mise.lock` onto a shared volume. This change settles the four boundaries #438 lists before any code: how a job gets the volume, who owns the install script, the volume's size and removal, and where wrq's own Rust tools come from. It is spec only (#439); the build is #440 (image and pin), #441 (volume and install script) and #442 (move wrq's own jobs).

## What Changes

- One **generic job image** (mise and system packages, no project tool), built and pinned by wrq; its tag is derived from its content, never bumped by hand.
- One **tools volume** `wrq-tools` per Docker host, mounted at `/opt/wrq/tools` into every CI job container. The name, path, labels and size cap are defined once in `wrq-core`; the Forgejo one-job's `container.options` and the compose override of a `wrq run` job (`tools = true` in the job file) are both rendered from that definition.
- One **install script** `wrq-tools-install`, shipped in the image. It fixes where mise and every download go, takes one `flock`, counts a tool installed only when mise says so, and records verified allowlisted downloads separately.
- The volume is labelled `wrq.persistent=true`, so no sweep or `just docker-clean` removes it; only the owner drops it. Its growth shows in the Hosts page's disk figure and is bounded by a cap the script enforces.
- wrq's own Rust tools come from the repository's `mise.lock`; the gate runs on the generic image.

## Capabilities

### New Capabilities

- `tools-volume`: the volume, the mount, the install script, the size cap.

### Modified Capabilities

- `host-config`: the `[tools]` table (`max_size`).
- `job-file`: a container job's `tools` field.
- `forgejo-ci-job`: the one-job's task containers mount the volume.
- `forgejo-ci-cleanup`: the volume is never removed or reported as retained (a modified requirement).
- `ci-runs`: the recipes run in a source image built from the generic job image; its content tag is derived from its inputs, while workflows and host config name `wrq-job:current`; `pins` checks the alias, content pin and `mise.toml`.

## Impact

Design only in this change. The build touches `wrq-core` (a `tools_volume` module, `compose_override`, `host_config`, `job_file`), `wrq-coordinator` (`forgejo`), `wrq-runner` (`forgejo_cleanup`, volume creation), `docker/`, `just/`, `.wrq.toml`, `docker.compose/ci.yml`, `GLOSSARY.md`, `docs/`.

## Non-goals

arm64; the TLA and Quint engine images (they hold engines, not project tools); the external project's repository and its `mise.lock`; per-project volumes or isolation between projects on the volume; any change to the `cargo-registry` and `sccache` volumes, which stay other tenants' (the gate keeps using them).
