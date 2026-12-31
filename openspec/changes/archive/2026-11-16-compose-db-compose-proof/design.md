## Context

The stored CI Compose fixtures define the shape. The example adapts their work
to a SQL query and cache writes, using its own image built from mirrored PostgreSQL
Alpine. This supplies `psql` without installing packages during a test. The mirror
is reachable from the job host; Docker Hub is not a reliable prerequisite there.

## Decisions

- Keep `docker.compose/ci.yml`, `db.yml`, `context: ..` and an entrypoint argument
  before the job-file command. Inherit `job-pg` and privileged `job-dtest`.
- Give both services deliberately different Compose CPU/memory values; inspect
  live containers to prove the generated override wins and preserves CPU shares.
- Supply every required Compose variable in each job's `env`, including a unique
  run value derived from `${WRQ_JOB_ID}`. Bind `/dev/null` through a
  variable to exercise resolution without a daemon-specific socket path.
- Keep external registry/target volumes; remove exchange and database data volumes,
  network, containers and recorded built images after completion.
- Extend the existing CLI Docker fixture. Submit from a copied example, inspect
  while a test-only `hold` argument pauses the completed work, then release it and
  wait for cleanup. Real SQL and a copied result establish successful execution.
- The normal job uses the default host refusal of privilege. The privileged job
  checks missing declaration, missing host switch, both missing, and both present.
  Assert the accepted service is named by status and its limits remain set.

## Risks and tradeoffs

A cold image pull needs mirror access and is an environment prerequisite. A hold
has a finite deadline, and fixtures cancel active jobs and remove retained volumes
on teardown. External volumes are unique per submission for isolation; a real
project can instead give caches a stable checkout-specific name.

## Verification

Fail the example contract test before adding the files; then run it without a
Docker socket. Run the CLI database tests on the job host through `just ci test` and on the
local Docker daemon. Run clippy, the full normal push gate, format last, and strict
OpenSpec validation before review.
