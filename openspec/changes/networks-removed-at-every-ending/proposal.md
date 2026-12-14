## Why

Issue #290: the pve operator found 13 leaked wrq compose networks (`wrq-ci-*`, `wrq-acceptance*`, no containers in
them); Docker's default pool holds about 15, so gates failed with "no available non-overlapping IPv4 address
pool". The causes are on the issue. The one still open on main: a CI job run by a wrq runner (`wrq run gate`,
`just ci` through wrq) that ends by cancel, timeout, oom or a crash never reaches its `leaks` step, and what its
tests created carries the test runner's id and only `wrq.ci.run=<job id>`, so the job's cleanup (which selects by
its own `wrq.runner`) and the sweep never match it.

## What Changes

- A job's cleanup, run on every ending in the code path that settles the outcome, also removes the containers,
  networks and volumes labelled `wrq.managed=true` and `wrq.ci.run=<the job's id>` (never a persistent volume),
  each after its inspected labels say so. A later `poll` of an attempt that ended uncleaned repeats it.
- `just/scripts/ci-clean.sh` tries a removal again (up to three times, a second apart) before it calls an object left.
- The Docker acceptance check of a job set's endings covers timeout as well, and a network made under the job's run
  label.

## Capabilities

### Modified Capabilities
- `container-runner`: a job's cleanup also removes what its own processes made under its run label.

## Impact

`crates/wrq-runner` (`docker.rs`, `lifecycle.rs`, tests), `just/scripts/ci-clean.sh`, `crates/wrq-cli/tests/ci_clean.rs`,
`just/README.md`.

## Non-goals

The gate's `leaks` step already lists and names networks (#254); it is unchanged. A job whose cleanup ran before
this change (`cleaned` already set) is not cleaned again: `just docker-clean` (#184) removes what it left.
