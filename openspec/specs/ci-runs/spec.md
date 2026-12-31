# ci-runs Specification

## Purpose

Run wrq's existing recipes on a limited remote Docker host, retain complete logs,
and report compact step results while isolating and cleaning each CI run's resources.

## Requirements

### Requirement: Remote recipes use the same local recipe

`just ci gate`, `just ci test <filterset>` and `just ci clippy` SHALL execute the
root recipe in a source image on `WRQ_CI_DOCKER_CONTEXT` (default `default`). CPU and
memory caps SHALL default to 4 and 8g. `just ci image <rust>-<revision>` SHALL
build the tool image on that host, and pins SHALL reject a Rust/tag mismatch.
Only Docker, just and the Mac's standard shell tools SHALL be needed locally.

#### Scenario: filtered tests
- **WHEN** an agent runs `just ci test 'test(docker_acceptance_)'`
- **THEN** the same nextest recipe selects that filter inside the CI container

### Requirement: Report steps and retain the full log

Every invocation SHALL retain stdout and stderr in `tmp/ci-<recipe>.log` and
print only a delayed running line, result lines with summaries, failed-step
errors and its own result last. Gate steps SHALL include checks, clippy,
compilation, tests (count and slowest test/time), CRAP, coverage and docs.
TERM, INT and HUP SHALL be forwarded with a final report and corresponding exit
143, 130 and 129. Unrun or zero selected tests SHALL fail.

#### Scenario: failing test
- **WHEN** a test fails
- **THEN** its step and run fail and a compact error names the test and panic

#### Scenario: exit-zero incomplete nextest
- **WHEN** nextest reports an unrun test count but exits zero
- **THEN** the test step fails and the report names the unrun count

#### Scenario: late stderr at the container boundary
- **WHEN** nextest's stderr diagnostics and Summary arrive near the failed-step marker
- **THEN** they precede that marker in one container output stream and the report
  attributes the failure and Summary to tests rather than compilation

#### Scenario: a test killed for memory
- **WHEN** a failed tests step contains a positive cgroup `oom_kill` counter
- **THEN** the report includes that evidence beside the killed test and Summary

### Requirement: Isolated CI resources and bounded concurrency

Submitted CI jobs SHALL have a unique labelled Compose project, shared external cargo
registry and sccache volumes, and a disposable target volume per attempt, never per
checkout. With the host's `storage.scratch_dir` configured, the target volume SHALL
be backed by its attempt directory under that root; otherwise the daemon SHALL provide
its default volume storage. The runner SHALL clean the volume and its scratch directory
with the attempt, without removing the shared caches or another attempt's resources.

#### Scenario: overlapping CI jobs with scratch configured
- **WHEN** two CI jobs from the same checkout run on a host with `storage.scratch_dir`
- **THEN** each target volume uses its own attempt directory under that root, and
  neither shares target output with the other

#### Scenario: CI job without scratch configured
- **WHEN** a CI job runs on a host without `storage.scratch_dir`
- **THEN** its disposable target volume uses the daemon's default volume storage
  and is removed with the attempt

#### Scenario: interrupted test job
- **WHEN** a CI test job is interrupted while tests have sibling containers
- **THEN** its siblings and disposable target volume are removed, caches survive and
  other jobs remain

The retired direct-script CI route used an interim `WRQ_CI_SLOTS` limit and a cleanup
owner that outlived the client; its tests and gate mounted the rootless Podman socket.
Current submitted jobs use the queue for admission, and tests of the gate use fake Docker
without a socket.
