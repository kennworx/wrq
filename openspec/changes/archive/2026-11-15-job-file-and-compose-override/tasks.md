## 1. Job file

- [x] 1.1 Parse memory sizes and timeouts, refusing zero and unknown units
- [x] 1.2 Parse `.wrq.toml` into container jobs, naming a missing field
- [x] 1.3 Find the default job file up to the git root
- [x] 1.4 Clamp a timeout to a host cap

## 2. Compose override

- [x] 2.1 Read a compose file: services started, `extends`, bind mounts, created volumes and networks
- [x] 2.2 Generate the override: cpuset, cpus, mem_limit, command, labels
- [x] 2.3 Refuse bind mounts of the job tree, undeclared and unused sidecars, wrong CPU counts
- [x] 2.4 Check it against the fixture's `docker.compose/ci.yml`

## 3. Review fixes

- [x] 3.1 Refuse a sidecar that is the job's own service
- [x] 3.2 Count `links`, `volumes_from` and `service:` namespaces as started services
- [x] 3.3 Refuse bind sources that need interpolation; merge mounts by target before checking them
- [x] 3.4 Leave an external `default` network alone; label volumes with no name by replacing them
- [x] 3.5 Refresh the Compose fixtures and check the privileged `job-dtest`
- [x] 3.6 A service may be called `container`; generated volume names avoid declared ones; fixtures are byte-exact
