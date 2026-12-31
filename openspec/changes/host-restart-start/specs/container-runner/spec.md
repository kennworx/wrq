## MODIFIED Requirements
### Requirement: Recover and sweep safely
Startup SHALL settle persisted attempts from containers and files, idempotently. An active
container attempt whose containers are gone, whether the host rebooted or not, and that carries no
stop marker, SHALL end with error: interrupted by a host restart (exit code 70, logs kept); a model
check with a complete checkpoint SHALL become paused instead. Maintenance SHALL list resources by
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

#### Scenario: A job lost with the host
- **WHEN** the runner starts and a job the ledger shows as running has no container
- **THEN** the job ends with exit code 70 and the reason `interrupted by a host restart`, with its logs kept
- **AND** queued jobs stay queued and run in their order

#### Scenario: A model check lost with the host
- **WHEN** the lost job is a TLA or Quint check with a complete checkpoint
- **THEN** it becomes paused, and `wrq tla resume` continues it

#### Scenario: A start that was cut off
- **WHEN** an attempt whose start never completed has no container
- **THEN** it ends `attempt container missing or start interrupted`
