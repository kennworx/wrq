## Implementation

- [x] Tests on the fake Docker, run first against main: `a_job_that_ends_in_any_way_leaves_nothing_labelled_with_it`,
  `the_shared_caches_survive_every_ending` and `a_running_or_paused_jobs_objects_are_never_swept` passed;
  `a_volume_of_an_ended_job_is_swept_after_ten_minutes` and `a_volume_of_an_unknown_job_is_swept_after_ten_minutes`
  failed.
- [x] The default orphan grace is 10 minutes, counted from the later of creation and the job's end.
- [x] Validate the OpenSpec change and run project checks.
