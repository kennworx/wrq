## 1. Cutover preparation (#288, steps 1 to 2)

- [x] `forgejo.job_label` in the host config; the poll places only jobs that carry it.
- [x] `WRQ_RUNNER_SECRETS` mounts Podman secrets into the runner's unit; a bad name is refused before anything is created.
- [x] `[forgejo]` in `examples/job-host/host.toml`; the secrets, the registration and the cutover and rollback commands in the operator guide.
