# Privileged container jobs

A Compose service with `privileged: true` needs two explicit consents, as decided
by the owner on 2026-11-15 in.
Declare `privileged = true` beside the job's `service` to name that service:

```toml
[jobs.dtest]
kind = "container"
compose = "docker.compose/ci.yml"
service = "job-dtest"
privileged = true
cpus = 2
memory = "2g"
timeout = "5m"

[jobs.dtest.sidecars.db]
# The sidecar shares the job's CPUs and memory and declares nothing.
# Set privileged = true here only if db itself is privileged.
```

The host operator must also set top-level `allow_privileged = true` in the host
config, before any TOML table. It defaults to false, and the
[pve example](../examples/mgr-host/host.toml) explicitly keeps it false. Restart the
coordinator after changing the host config.

Submission reads the uploaded Compose project, follows `extends`, and checks each
service the job starts. Missing job-file consent, host consent, or both produces
one refusal line naming the service and what is missing; the job is not queued.
Compose privilege must be a literal boolean, so it cannot depend on variables in
the runner environment or `.env`. Simple YAML merge defaults are expanded; nested
service merge keys are refused, so use `extends` for nested defaults.
Unstarted privileged services need no consent.
The job-file declaration permits Compose privilege; it does not turn it on.

`extends.file` and `extends.service` must be literal strings, including shorthand
`extends`. Selectors containing `$` are refused, including escaped dollars, so a
variable cannot change which inherited service is checked. Job environment
variables remain supported elsewhere in Compose, such as build args and volumes.

`wrq status` and `wrq ls` append `privileged=job-dtest` for an accepted privileged
service. JSON includes `privileged_services`, a list of service names. These names
survive coordinator restart without exposing the private job declaration.

wrq still pins each accepted privileged service to its assigned CPUs and sets its
CPU and memory limits, including sidecars. **A privileged container can step
outside both CPU and memory limits.** Enable the host switch only for projects
whose privileged code the operator accepts.
