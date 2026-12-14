## MODIFIED Requirements

### Requirement: Build the one-job request

For a waiting CI job's handle, repository and profile (CPUs and memory), the coordinator SHALL build a container job request that runs `forgejo-runner one-job --handle <handle>` with a config path in the host's runner image.

#### Scenario: Request contents

- **WHEN** a request is built for a waiting CI job
- **THEN** it carries the profile's CPUs and memory, the CI priority from host config, and a timeout of the host's CI cap plus its grace period
- **AND** it names the generated config and the shared registration as local files to be copied into the container before it starts
- **AND** at start it mounts a directory containing only this job's filtering Docker socket, not the daemon socket, and names the filtering socket with `DOCKER_HOST`
- **AND** its generated `container.network` names this job's labelled default network, for the runner's task and service containers
- **AND** it does not bind-mount its job tree, which holds only its compose file

#### Scenario: A job with the default profile

- **WHEN** a request is built for a handle with the default profile
- **THEN** it asks for 4 CPUs and 8 GiB and runs the one-job command for that handle

#### Scenario: The timeout includes the grace

- **WHEN** the CI cap is 30 minutes and the grace is one minute
- **THEN** the request's timeout is 31 minutes and the runner's `runner.timeout` is 30 minutes

#### Scenario: A handle that is not a single token

- **WHEN** the handle is empty, starts with `-` or contains whitespace
- **THEN** the request is refused without repeating the handle

## ADDED Requirements

### Requirement: Filter the one-job Docker socket for placement

The runner SHALL start a filtering Docker socket for each Forgejo one-job and close it on settlement. The socket SHALL forward Docker-compatible API operations without changing their semantics except for container creation.

#### Scenario: Set placement during container create

- **WHEN** one-job submits a Docker-compatible `POST /containers/create`, including with an API version prefix
- **THEN** the filter reads that job's current published ledger cpuset inside the create call and forwards the create with that cpuset in `HostConfig.CpusetCpus`
- **AND** it records task ownership on the request without replacing Forgejo's labels or changing admission

#### Scenario: Reclaim or grow a lent CI job

- **WHEN** the runner moves a CI job with a tracked filtering socket to another cpuset
- **THEN** it defers the move while a create is in flight, without imposing a deadline on the create, and only then publishes the new cpuset and moves the one-job and its existing task containers, including those without Forgejo's labels, without changing their restart policies
- **AND** a task container that has exited or disappeared counts as moved
- **AND** a later create gets the new cpuset

#### Scenario: A placement operation's outcome is unknown

- **WHEN** the runner loses the engine's reply to a create or cpuset update it sent
- **THEN** it refuses to move that job, including after socket recovery
- **AND** a caller disconnect alone does not stop the runner from waiting for the engine's reply

#### Scenario: Incompatible create options

- **WHEN** a create requests its own nonempty `CpusetCpus`, privileged operation, or an explicit host network, PID, IPC, UTS, user or cgroup namespace
- **THEN** the filter refuses it before forwarding

#### Scenario: The filter cannot start

- **WHEN** the filtering socket is unavailable at start
- **THEN** the one-job does not start, and the start error names the socket failure

#### Scenario: Stream through the socket

- **WHEN** one-job makes an exec, logs, start, wait, or other non-create request
- **THEN** the filter forwards it without rewriting the request and streams bodies and upgraded connections
