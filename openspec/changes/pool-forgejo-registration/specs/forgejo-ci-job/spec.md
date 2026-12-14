## MODIFIED Requirements

### Requirement: Build the one-job request

For a waiting CI job's handle, repository and profile (CPUs and memory), the coordinator SHALL build a container job request that runs `forgejo-runner one-job --handle <handle>` with a config path in the host's runner image.

#### Scenario: Request contents

- **WHEN** a request is built for a waiting CI job
- **THEN** it carries the profile's CPUs and memory, the CI priority from host config, and a timeout of the host's CI cap plus its grace period
- **AND** it names the generated config and identifies the registration by its legacy path or by a runner-local reference without a usable legacy path
- **AND** the executing runner prepares the local files for one-job before the container starts
- **AND** it makes the Docker daemon's socket available through `DOCKER_HOST`, and may bind-mount a configured CA file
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

### Requirement: Keep secrets out of the request

The request SHALL identify the registration by its legacy local path or by the configured `registration_secret` name. A named request SHALL NOT include a usable legacy path. It SHALL NOT include any credential value in the request, its Debug output or an error. The executing runner SHALL resolve the name in its own secret store, requiring a regular file with mode 0600. The coordinator SHALL poll a forge configured with a registration name without reading a registration file.

#### Scenario: A registration file holds a secret

- **WHEN** a request is built for a registration file that contains a secret value
- **THEN** the request and its Debug output do not contain that value

#### Scenario: A named registration is absent on the executing runner

- **WHEN** the executing runner cannot read the requested registration name
- **THEN** it refuses the start before creating containers and names the reference in the error without revealing credential values

## ADDED Requirements

### Requirement: Place Forgejo CI with a registration reference by normal pool rules

For a forge with a configured registration name and no other one-job host-local file dependencies, the coordinator SHALL apply normal pool placement on the settings host's platform without pinning the CI job to that host. The coordinator SHALL preserve host pinning for a legacy registration path, a configured CA file or a non-default Docker socket path.

#### Scenario: The first eligible host is busier

- **GIVEN** two eligible hosts of the same platform and a waiting Forgejo job with a registration name and no other host-local file dependencies
- **WHEN** the host supplying settings is busier than the other host
- **THEN** the coordinator places the job on the other host
- **AND** the executing runner reads its own registration by that name

#### Scenario: A Forgejo job still needs a host-local file

- **GIVEN** a Forgejo job with a registration name and a CA file or a non-default socket on the settings host
- **WHEN** another host of the same platform has room for the job
- **THEN** the job remains pinned to its settings host
