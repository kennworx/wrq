## ADDED Requirements

### Requirement: Every runner has an instance id
A runner SHALL have an instance id, random, made at its first start and kept in its state directory so
that it survives a restart. The runner SHALL put it on every resource it creates as `wrq.runner=<id>`
(`wrq.image.runner` on an image build), beside the existing wrq labels. A state directory whose kept id is
malformed SHALL be refused, not given a new id.

#### Scenario: A restart
- **WHEN** a runner restarts on the same state directory
- **THEN** it has the same instance id

#### Scenario: A job is started
- **WHEN** the runner starts a job
- **THEN** its containers, networks, volumes, persistent volumes and image builds carry the runner's id

## MODIFIED Requirements

### Requirement: Recover and sweep safely
Startup SHALL settle persisted attempts from containers and files, idempotently. A host reboot
SHALL end an active container attempt with error: host restarted. Maintenance SHALL list resources by
the one label `wrq.runner=<own instance id>`, read each returned object's own labels, and sweep only an
object whose `wrq.runner` and `wrq.host` equal this runner's, for an unknown or ended job, after the
orphan grace period. An object of another runner that shares the host name, and a legacy object without
`wrq.runner`, SHALL NOT be swept; `just docker-clean` removes a legacy object when it is old. Two runners
on one Docker host SHOULD still have distinct host names. Persistent volumes SHALL be excluded from this
sweep.

#### Scenario: Repeat recovery
- **WHEN** an ended attempt is observed again
- **THEN** its outcome and end time do not change, and interrupted cleanup can be repeated

#### Scenario: Two runners share a host name
- **WHEN** two runners on one Docker host share the host name `job-host` and one sweeps
- **THEN** it removes its own orphans and none of the other runner's resources, even when the Docker
  listing returns them

#### Scenario: A legacy object
- **WHEN** an object has the host label and no `wrq.runner`
- **THEN** the sweep leaves it in place
