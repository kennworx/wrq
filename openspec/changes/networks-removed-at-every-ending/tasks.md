## Implementation

- [x] Find which creator left which kind of network, and why `leaks` did not fail (comment on #290).
- [x] The job's cleanup removes what its processes made under `wrq.ci.run=<job id>`.
- [x] `ci-clean.sh` retries a removal before it reports an object left.
- [x] Tests: `a_job_cleanup_removes_what_its_processes_made_under_its_ci_run_label`,
  `docker_nothing_is_left_once_a_job_set_ends_and_the_runner_is_idle` (timeout and a made network),
  `ci_cleanup_tries_a_network_again_before_it_calls_it_left`.
- [x] Say it in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
