## MODIFIED Requirements

### Requirement: Every service the job starts is pinned and limited
The override SHALL set `cpuset`, `cpus` and `mem_limit` on the job's service and on every service it starts through `depends_on`. Every service SHALL be pinned to all the CPU ids assigned, sorted, so the services share the job's quota, and at least as many ids as the job's CPUs SHALL be assigned: when more are, the override SHALL use the lowest ones, as many as the job's CPUs (a ledger that reserved the sum of the services leaves the rest idle). A service's `cpus` and `mem_limit` SHALL be the job's, or the cap its sidecar declares when that is lower.

#### Scenario: A job with a database
- **WHEN** a job of 4 CPUs and 8g with a sidecar capped at 2 CPUs and 4g is given ids 0 to 3
- **THEN** both services get `0-3`, the job's service 4 CPUs and 8g, and the sidecar 2 CPUs and 4g

#### Scenario: Too few CPUs
- **WHEN** 3 ids are given to a job that asks for 8
- **THEN** no override is made and the error says 8 were asked and 3 assigned

#### Scenario: More CPUs than the quota
- **WHEN** 12 ids are given to a job that asks for 8, with two sidecars capped at 2 CPUs
- **THEN** every service is pinned to the lowest 8 ids and the job runs

## RENAMED Requirements

- FROM: `### Requirement: Every service started is declared, and every sidecar is started`
- TO: `### Requirement: Every declared sidecar is started`

## MODIFIED Requirements

### Requirement: Every declared sidecar is started
The services a job starts SHALL be its service and what that needs: `depends_on`, and the services named in `links`, `volumes_from` and a `service:` value of `network_mode`, `ipc` or `pid`, followed through `extends`. A service started needs no declaration and shares the job's quota. A declared sidecar the job does not start, and a sidecar that is the job's own service, SHALL each be an error naming the service.

#### Scenario: An undeclared database
- **WHEN** the job starts `db` and declares no sidecar `db`
- **THEN** `db` is pinned to the job's CPUs and limited to the job's memory

#### Scenario: A database joined by network mode
- **WHEN** the job's service has `network_mode: "service:db"` and `db` is not declared as a sidecar
- **THEN** `db` is pinned to the job's CPUs and limited to the job's memory

#### Scenario: A sidecar named like the job's service
- **WHEN** `[jobs.gate.sidecars.job]` is declared for `service = "job"`
- **THEN** the job file is refused, and so is an override for a job built so
