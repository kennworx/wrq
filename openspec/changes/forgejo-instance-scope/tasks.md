## Implementation

- [x] `ForgejoScope` and the `scope` key with its refusals (`host_config.rs`).
- [x] The instance poll and the job's repository id (`forgejo.rs`, `forgejo_ci.rs`).
- [x] Tests: `forgejo_scope_defaults_to_repositories_and_instance_takes_no_list`,
  `forgejo_scope_and_repositories_must_agree_and_the_message_names_the_key`,
  `forgejo_instance_route_returns_jobs_with_their_repository_id`,
  `the_instance_scope_polls_the_admin_route_once_and_takes_a_job_of_an_unlisted_repository`,
  `the_repositories_scope_polls_each_listed_repository_as_before`,
  `docker_forgejo_instance_scope_runs_a_job_of_an_unlisted_repository`.
- [x] The main specs' "Configure the polling interval" and "Forgejo CI settings have defaults" no longer require a repository list.
- [x] Validate the OpenSpec change and run project checks.
- [x] The example and the operator guide use the instance scope, and name the secrets the owner creates:
  the administrator's `read:admin` token and an instance runner registration.
