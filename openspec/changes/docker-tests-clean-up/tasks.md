## Implementation

- [x] Name the Docker-backed tests that leak (comment on #254).
- [x] A scratch guard for the runner's Docker tests, the coordinator's `ended_job` and TLA tests and the CLI client test.
- [x] `just/scripts/ci-leaks.sh` and the gate steps `leaks-before` and `leaks`; an output case for a gate that leaks.
- [x] Tests: `docker_a_test_that_panics_mid_way_leaves_nothing_on_the_host`,
  `docker_nothing_is_left_once_a_job_set_ends_and_the_runner_is_idle`, `just/tests/ci-leaks-test.sh`,
  `gate.fail-leaks`.
- [x] Say it in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
