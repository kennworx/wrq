## Implementation

- [x] Make and keep the instance id in the state directory (`instance.rs`).
- [x] Label what the runner creates with `wrq.runner` (override stamp, builds, persistent volumes).
- [x] Select the sweep by `wrq.runner=<own id>`, verify the labels, and put Docker behind a trait for tests.
- [x] Tests: `a_runners_sweep_never_removes_another_runners_resources`,
  `a_runner_keeps_its_instance_id_across_a_restart`, `legacy_objects_without_a_runner_label_are_not_swept`,
  `the_sweep_still_removes_this_runners_own_orphans`, and the Docker-backed
  `docker_runners_sharing_a_host_name_keep_each_others_resources`.
- [x] Say it in `GLOSSARY.md`, `just/README.md` and `docs/pve-operator.md`.
- [x] Validate the OpenSpec change and run project checks.
