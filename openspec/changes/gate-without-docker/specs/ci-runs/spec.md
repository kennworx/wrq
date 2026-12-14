## MODIFIED Requirements

### Requirement: Isolated CI resources and bounded concurrency

Each run SHALL have a unique labelled Compose project, shared external cargo
registry and sccache volumes, and a target volume per checkout.

#### Scenario: interrupted test run
- **WHEN** the CI invocation is interrupted while its container runs
- **THEN** its resources are removed by label, caches survive and other runs remain

An interim `WRQ_CI_SLOTS` limit SHALL prevent unbounded concurrent runs. No recipe's
container SHALL mount a Docker socket, and its `DOCKER_HOST` SHALL name an address
nothing answers. The run's cleanup owner alone SHALL receive the socket and SHALL clean
only that run's containers, networks, images and temporary volumes on completion or
interruption. Concurrent runs SHALL not corrupt shared target output. Test images SHALL
use a reachable mirror with prerequisite failures documented.

#### Scenario: uncatchable client loss
- **WHEN** a clippy, test or gate client dies during launch, execution or cleanup
- **THEN** an owner started before the recipe's resources cleans them independently,
  the recipe's container has no socket, and its slot is held until remote resources are gone

## ADDED Requirements

### Requirement: The gate's tests never reach a real Docker
A test SHALL run on the fake Docker unless it is in the `e2e` set: a module whose name starts
with `e2e`, in a file whose name has `e2e` in it. No nextest run SHALL take a test of the `e2e`
set unless it asks for the `e2e` profile. The gate SHALL fail at the step `no-docker` when a
test file outside the set names a Docker socket or `DOCKER_HOST`, or runs `docker` without the
fake, unless `just/lib/docker-text.txt` lets that file through with its reason. `just e2e`
SHALL run the `e2e` set only, on the machine's own Docker, and SHALL fail naming, and remove,
every container, network and volume of its run that the tests left.

#### Scenario: A test runs the real docker
- **WHEN** a test file outside the `e2e` set runs `Command::new("docker")` and holds no `FakeDocker`
- **THEN** the gate fails at `no-docker`, naming the file and the line

#### Scenario: A run of every test
- **WHEN** `cargo nextest run --workspace` or `just ci test 'all()'` runs
- **THEN** no test of the `e2e` set runs

#### Scenario: An e2e test leaves a volume
- **WHEN** a test of `just e2e` ends and a volume of the run is left
- **THEN** `just e2e` fails naming the volume and removes it
