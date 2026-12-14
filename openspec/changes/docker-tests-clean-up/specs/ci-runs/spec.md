## ADDED Requirements

### Requirement: The gate fails when a test leaves a Docker object
When `WRQ_CI_RUN` is set, the gate SHALL list the containers, networks and volumes labelled
`wrq.ci.run=<the run>` before its tests and again after them, whether the tests passed or not. It SHALL fail
with a step `leaks` that names each object present after and not before, and SHALL remove those objects.
An object of another run SHALL NOT be counted. A Docker-backed test SHALL remove what it created when it
ends, fails or panics.

#### Scenario: A test leaves a container
- **WHEN** a test of the gate ends and its job's container and network still carry the run's label
- **THEN** the gate fails at `leaks`, naming the container and the network, and removes them

#### Scenario: A test panics with its job running
- **WHEN** a Docker-backed test panics while its job runs
- **THEN** no container, network or volume with its runner's id is left on the host
