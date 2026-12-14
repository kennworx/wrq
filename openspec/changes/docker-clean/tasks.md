## Implementation

- [x] Failing script-level tests with a fake Docker client: `unlabelled_objects_and_other_tenants_are_never_removed`, `pinned_and_in_use_objects_are_kept`, `dry_run_removes_nothing`, `old_unused_labelled_objects_are_removed_and_reported`.
- [x] `just/scripts/docker-clean.sh` and `just/lib/docker-clean.jq`, and the `docker-clean` recipe.
- [x] Document it in `just/README.md`.
- [x] Validate the OpenSpec change and run project checks.
