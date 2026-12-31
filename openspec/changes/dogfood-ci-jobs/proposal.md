## Why

Issue #166, step 1 of the dogfood chain (#166, #167, #168): wrq's own CI recipes should be jobs that
wrq runs, so that its queue replaces the per-machine interim slot (`WRQ_CI_SLOTS`) that counts only the
runs of one machine.

## What Changes

- A root `.wrq.toml` declares the container jobs `clippy`, `test` and `gate` over the existing
  `docker.compose/ci.yml` (4 CPUs, 8 GiB, timeouts 30m, 45m and 1h; the three persistent volumes of
  `just ci`). `wrq run test -- 'test(name)'` appends the filterset after `-E`.
- `docker.compose/ci.yml` takes the run id from `WRQ_JOB_ID` and the image tag and target volume
  suffix from the job's `CI_TAG` and `CI_CHECKOUT` when they are set, since a job file cannot set a
  `WRQ_` variable. `just ci` still exports `WRQ_CI_RUN`, `WRQ_CI_TAG` and `WRQ_CI_CHECKOUT` and
  behaves as before.

## Capabilities

### Modified Capabilities
- `ci-runs`: the recipes are also jobs of the root job file.

## Impact

`.wrq.toml`, `docker.compose/ci.yml`, tests (`crates/wrq-core/tests/wrq_ci.rs`,
`crates/wrq-cli/tests/support/dogfood.rs`) and `just/README.md`. `just ci` itself is unchanged.

## Non-goals

Making `just ci` use the jobs (#167) and deploying the runner on the job host (#168).
