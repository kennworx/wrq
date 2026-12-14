## MODIFIED Requirements

### Requirement: Check bind sources on the resolved Compose config
Before creating volumes or containers, the runner SHALL resolve the merged Compose config
with the saved attempt environment and check every started service's bind sources against
the whole job tree. Tree binds SHALL be refused with the service and normalized resolved
path; external paths and named volumes SHALL be accepted. Resolution, decoding or invalid
source failures SHALL end the attempt as error.

#### Scenario: A socket default outside the job tree
- **WHEN** a service mounts `${SOCKET:-/run/user/1000/podman/podman.sock}:/var/run/docker.sock`
- **THEN** the runner accepts the resolved external socket path and starts the job

#### Scenario: A variable points into the job tree
- **WHEN** the saved environment or project `.env` resolves a started service's bind source into the tree
- **THEN** the attempt ends error naming the service and resolved path before creating resources

#### Scenario: Compose cannot resolve a required source
- **WHEN** a mount uses an unset required variable
- **THEN** the attempt ends error before creating resources, without exposing Compose output
- **AND** missing or nonabsolute resolved bind sources are likewise refused

#### Scenario: wrq's own CI Compose file
- **WHEN** a job uses the unmodified `docker.compose/ci.yml`, service `job` and command `[gate]`
- **THEN** the runner accepts its two shared cache volumes, and the service mounts no Docker socket
