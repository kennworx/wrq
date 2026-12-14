## MODIFIED Requirements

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
