## Implementation

- [x] An ended job clears its checkpoint unless it pauses; the archive sweep and the references sent to runners ignore an ended job's checkpoint.
- [x] A runner prunes an ended attempt's checkpoint the coordinator does not name.
- [x] Cleanup (and so maintenance) removes the engine directories of an ended model check's copied state.
- [x] Tests: `only_a_paused_job_keeps_its_checkpoint_every_other_ended_job_loses_it`,
  `a_checkpoint_an_older_state_left_on_an_ended_job_is_pruned`,
  `docker_runner_pruning_drops_the_checkpoint_of_an_ended_attempt_the_coordinator_released`,
  `an_ended_model_checks_cleanup_drops_its_copied_engine_state_and_keeps_its_facts`,
  `maintenance_drops_the_engine_state_of_an_attempt_cleaned_before_it_existed`,
  `cleanup_keeps_a_container_jobs_declared_outputs_and_a_running_attempts_state`.
- [x] Say what stays on the host in `docs/pve-operator.md`.
- [x] Validate the OpenSpec change and run project checks.
