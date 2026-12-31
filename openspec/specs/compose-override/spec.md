# compose-override Specification

## Purpose
Pin and limit every service a container job starts, including its sidecars, and label the resources
its compose project creates with the job id and host so cleanup can find them. Reject bind mounts of
the job tree.
## Requirements
### Requirement: Refuse includes that cannot be validated
Compose files containing `include` SHALL be refused explicitly until included services,
resources and mounts can be validated. The runner SHALL NOT silently accept unvalidated includes.

#### Scenario: An included compose file
- **WHEN** a compose file declares `include` in short or long form
- **THEN** validation fails with an error naming `include`

### Requirement: Every service the job starts is pinned and limited
The override SHALL set `cpuset`, `cpus` and `mem_limit` on the job's service and on every service it
starts through `depends_on`. The CPU ids assigned SHALL divide among the services, sorted, with the job's
service first, none shared and none left over, and the number assigned SHALL equal the job's CPUs.

#### Scenario: A job with a database
- **WHEN** a job of 4 CPUs with a 2-CPU sidecar is given ids 0 to 5
- **THEN** the job's service gets `0-3` and the sidecar `4-5`

#### Scenario: The wrong number of CPUs
- **WHEN** 3 ids are given to a job that asks for 8
- **THEN** no override is made and the error says 8 were asked and 3 assigned

### Requirement: Every service started is declared, and every sidecar is started
The services a job starts SHALL be its service and what that needs: `depends_on`, and the services named in
`links`, `volumes_from` and a `service:` value of `network_mode`, `ipc` or `pid`, followed through
`extends`. A service started that the job file does not declare as a sidecar, a declared sidecar the job
does not start, and a sidecar that is the job's own service SHALL each be an error naming the service.

#### Scenario: An undeclared database
- **WHEN** the job starts `db` and declares no sidecar `db`
- **THEN** the error names `jobs.<job>.sidecars.db`

#### Scenario: A database joined by network mode
- **WHEN** the job's service has `network_mode: "service:db"` and `db` is not declared as a sidecar
- **THEN** the error names `jobs.<job>.sidecars.db`

#### Scenario: A sidecar named like the job's service
- **WHEN** `[jobs.gate.sidecars.job]` is declared for `service = "job"`
- **THEN** the job file is refused, and so is an override for a job built so

### Requirement: Everything the project creates carries the job id and host
The override SHALL label every service, each network and volume the project creates, and the `default`
network unless the file declares it. It SHALL also label each service's build with the job id and host,
so cleanup can find its image. External volumes and networks, an external `default` among them,
SHALL not be declared. A volume with no name that a service mounts SHALL be replaced at its target by a
named volume `wrq-anon-<service>-<n>` declared with the labels.

#### Scenario: CI file with a database test job
- **WHEN** an override is made for the `job-dtest` job of the fixture's `docker.compose/ci.yml`
- **THEN** its services, the default network and the `exchange` volume are labelled, its external volumes
  are not mentioned, and the database's `/var/lib/postgresql` becomes a labelled named volume

### Requirement: Bind mounts of the job tree are rejected
A mount of a service the job starts SHALL be refused when its resolved bind source is in the job
tree. Literal tree binds MAY be refused while generating the override; sources requiring
interpolation or expansion SHALL be deferred to the runner's resolved Compose config check.
Mounts are those the service ends up with: one that replaces an extended service's mount at
the same target hides it.

#### Scenario: The checkout bound to the working directory
- **WHEN** a service mounts `..:/work` from `docker.compose/ci.yml`
- **THEN** no override is made and the error names the service and the path

#### Scenario: A source that defaults to the tree
- **WHEN** a service mounts `${TREE:-.}:/data`
- **THEN** the runner resolves the source and refuses it if it points into the job tree
- **AND** the refusal names the service and the resolved path

#### Scenario: A source that defaults to a host socket
- **WHEN** a service mounts `${SOCKET:-/run/user/1000/podman/podman.sock}:/var/run/docker.sock`
- **THEN** override generation accepts it for the runner to check after resolution

#### Scenario: A base mount replaced by a volume
- **WHEN** a service extends one that binds `./src:/data` and mounts the volume `cache:/data`
- **THEN** it is accepted

#### Scenario: The Docker socket
- **WHEN** a privileged service mounts `/var/run/docker.sock`
- **THEN** it is accepted and its other settings are left to the compose file

### Requirement: Arguments are appended to the job's command
The service of the job SHALL run the job's `command` with the arguments after `--` appended. Arguments
for a job with no `command` SHALL be refused.

#### Scenario: A filter
- **WHEN** `gate` has command `[gate]` and the arguments are `package(x)`
- **THEN** the command is `[gate, package(x)]`
