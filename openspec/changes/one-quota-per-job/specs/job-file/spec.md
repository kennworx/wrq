## MODIFIED Requirements

### Requirement: A job declares its CPUs, memory and timeout
A container job without `cpus`, `memory` or `timeout`, or with `cpus = 0`, SHALL be refused with an error naming the field by its path in the file. A sidecar SHALL declare nothing, or a cap (`cpus` and `memory`, each optional) inside the job's quota; a sidecar's `cpus = 0` SHALL be refused.

#### Scenario: Missing timeout
- **WHEN** job `gate` has no `timeout`
- **THEN** the error names `jobs.gate.timeout`

#### Scenario: A sidecar that declares nothing
- **WHEN** `[jobs.gate.sidecars.db]` has no fields
- **THEN** the job file is accepted and `db` shares the job's quota

#### Scenario: A sidecar that declares no CPU
- **WHEN** `[jobs.gate.sidecars.db]` has `cpus = 0`
- **THEN** the error names `jobs.gate.sidecars.db.cpus`

## RENAMED Requirements

- FROM: `### Requirement: A job's resources are the sum of its services'`
- TO: `### Requirement: A job's resources are its quota`

## MODIFIED Requirements

### Requirement: A job's resources are its quota
The CPUs and memory a job asks of a host SHALL be the job's own `cpus` and `memory`, which all its services share. A sidecar's cap SHALL never add to them.

#### Scenario: A job with a database
- **WHEN** the job has 4 CPUs and 8g and a sidecar is capped at 2 CPUs and 4g
- **THEN** the job asks for 4 CPUs and 8g
