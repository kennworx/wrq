## Implementation

- [x] Audit every removal, kill or stop of a container, network, volume or image (list on #234).
- [x] Job cleanup and the job container lookups select by `wrq.runner` and verify the inspected labels.
- [x] Scripts verify the owner label on the inspected object before removing it.
- [x] Tests: `a_sweep_never_removes_an_object_without_its_own_runner_id`,
  `a_job_cleanup_removes_only_its_own_labelled_objects`,
  `docker_clean_never_removes_unlabelled_or_foreign_objects`,
  `runner_down_removes_only_its_own_container_and_volumes`,
  `every_removal_in_a_script_checks_an_owner_label`, `ci_cleanup_removes_only_the_runs_labelled_objects`.
- [x] Say it in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
