## Why

Issue #254 (the owner's order of 2026-11-17, after the job host ran out of disk space): the Docker-backed tests that the
Workers' gates run left containers, networks and volumes on the job host (`wrq-<hex of a tmp dir>-acceptance-job-1`,
`wrq-*-default`). A test removed its objects only by running its job to the end, so an assertion, a wait
ceiling or a panic that came first left them, and the gate could not see it.

## What Changes

- Every test that starts a runner on the local Docker holds a guard whose `Drop` removes, panic included,
  every container, network, volume and built image carrying its runner's id, after checking the object's own
  inspected labels (`crates/wrq-runner/tests/support/scratch.rs`; `docker_fixture_tests::Created` and
  `owned::remove_runner_objects` for the coordinator and CLI tests).
- The gate lists, before and after its tests, the containers, networks and volumes labelled with its own run
  (`wrq.ci.run`) and fails, naming each, when one was not there before. It removes them too.
  The check runs whether the tests passed or not.
- A Docker test proves that, once a set of jobs has ended and the runner is idle, nothing carrying
  `wrq.managed=true` and the runner's id is left, and another that a test which panics mid-way leaves none.

## Capabilities

### Modified Capabilities
- `ci-runs`: the gate fails when an object of its own run survives its tests.

## Impact

`crates/wrq-runner/tests`, `crates/wrq-coordinator/src/*_tests.rs`, `crates/wrq-cli/tests`, `justfile`,
`just/scripts/ci-leaks.sh`, `just/tests/ci-leaks-test.sh`, `just/tests/ci-output-cases`, `just/README.md`.

## Non-goals

A test process killed by a timeout runs no `Drop`: the gate's check finds what it left and removes it.
Objects of a gate running beside this one are never counted.
