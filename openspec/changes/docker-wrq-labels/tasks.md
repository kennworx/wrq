## Implementation

- [x] Define the scheme in `GLOSSARY.md` and `just/README.md`.
- [x] Label job resources and builds in the compose override; stamp `wrq.created` in the runner.
- [x] Label the persistent volumes the runner creates.
- [x] Label the image builds, the CI guard, the CI shim's direct creates, `ci.yml`, the runner's container and volumes, and `dev.sh`.
- [x] Label the Docker test fixtures that create directly.
- [x] Script-level tests: `every_creating_script_passes_the_wrq_labels`, `pinned_images_carry_their_pin_label`.
- [x] Runner test: `the_runner_override_labels_job_resources_with_the_scheme`.
- [x] Validate the OpenSpec change and run project checks.
