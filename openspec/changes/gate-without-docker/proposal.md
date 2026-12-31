## Why

Issue #348 (the owner's order of 2026-11-19): the gate's tests must never use a real Docker. Its Docker-backed
tests started containers, networks and volumes on the job host's one Podman through a socket mounted into the gate; they
were 91 percent of its test time, leaked objects onto the host shared by another project and Forgejo, filled its disk and used up
its network pool. The earlier steps of #348 moved the tests onto the fake Docker of `wrq-fake-docker`; ten need a
real engine (a kernel memory kill, the real Quint and TLC, Compose's own config, a one-job that starts containers
through the socket, the shipped Compose database example and wrq's own `clippy` job).

## What Changes

- **The `e2e` set:** those ten, and the ignored proof that runs a whole gate as a job, sit in modules whose name
  starts with `e2e`, in files whose name has `e2e` in it. nextest's default filter leaves them out, so no
  `cargo nextest run --workspace`, `just ci test` or gate runs one. `just e2e` runs them, and only them, against
  this machine's own Docker (the `default` context), with the labelling shim first on `PATH`, and then removes
  and names whatever of the run they left.
- **No socket in the gate:** `docker.compose/ci.yml` has no `docker-job` service; the `test` and `gate` jobs of
  `.wrq.toml` and `ci-run.sh` use `job`, which mounts no socket and sets `DOCKER_HOST` to an address nothing
  answers. The CI image carries no labelling shim and the gate no `leaks` steps. The run's cleanup owner (the
  guard of `ci-run.sh`) keeps the socket: it runs no test, and it is the run's owner on the daemon.
- **A check:** the gate step `no-docker` fails when a test file outside the `e2e` set names a Docker socket or
  `DOCKER_HOST`, or runs `docker` without holding the fake; `just/lib/docker-text.txt` lists the files that name
  them as text only, each with its reason.

## Capabilities

### Modified Capabilities
- `ci-runs`: no CI recipe's container mounts a Docker socket; the gate's tests never reach a real Docker.
- `container-runner`: wrq's own CI compose file is accepted without a socket mount.

## Impact

`.config/nextest.toml`, `.wrq.toml`, `docker.compose/ci.yml`, `docker.compose/ci.Dockerfile`, `justfile`,
`just/scripts` (`ci-run.sh`, `ci-docker.sh`, `e2e.sh`, `no-docker-check.sh`, `ci-checks.sh`), `just/lib`,
`just/tests`, the test files of the `e2e` set, `AGENTS.md`, `just/README.md`, the operator guide,
`docs/compose-db.md`. It replaces the gate's `leaks` steps of `docker-tests-clean-up`: `just e2e` runs that
check now.

## Non-goals

A nightly e2e job on the job host (only if the owner asks). Converting the TLA maintenance test and the compose-db tests
to the fake.
