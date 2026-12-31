# Privileged container jobs

A Compose service with `privileged: true` needs permission from both the job
author and the host operator. In the job file, declare `privileged = true`
beside `service` for the main container or in the corresponding sidecar table
for a privileged sidecar:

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

Set host options before any TOML table and restart the manager after changing
the host config. The job-file declaration permits Compose privilege; it does
not turn it on.

#### `jobs.privilege-consent`

For each started privileged service, submission requires that service's `privileged = true` and top-level host `allow_privileged = true` (off by default). Before queuing, wrq names the service and any missing permissions. Unstarted services need no consent.

#### `jobs.privilege-resolution`

wrq follows `extends` and expands simple YAML merge defaults when checking privilege. It refuses nested service merge keys and nonliteral privilege values, so the runner environment and `.env` cannot turn privilege on.

Use `extends` for nested defaults.

#### `jobs.privilege-selectors`

`extends.file` and `extends.service` must be literal strings, including shorthand
`extends`. Selectors containing `$` are refused, including escaped dollars, so a
variable cannot change which inherited service is checked. Job environment
variables remain supported elsewhere in Compose, such as build args and volumes.

#### `jobs.privilege-record`

Public job records retain the accepted `privileged_services` list across manager restarts without exposing the private job declaration.

`wrq status` and `wrq ls` append `privileged=job-dtest` for an accepted privileged service.

#### `jobs.privilege-limits`

wrq still pins each accepted privileged service to its assigned CPUs and sets its CPU and memory limits, including sidecars.

**A privileged container can step
outside both CPU and memory limits.** Enable the host switch only for projects
whose privileged code the operator accepts.
