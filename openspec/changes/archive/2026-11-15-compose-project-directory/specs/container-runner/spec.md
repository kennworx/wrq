## ADDED Requirements

### Requirement: Use the compose file's directory as the project directory
Every Compose invocation SHALL use the first compose file's own directory as its project
directory, as `docker compose -f <file>` does by default. The job file's `compose` path SHALL
remain relative to the job tree root. Declared output paths SHALL remain relative to the
container's working directory.

#### Scenario: Nested Compose file in a CI project
- **WHEN** a job names `docker.compose/ci.yml` with `extends.file: db.yml` and build context `..`
- **THEN** Compose reads `docker.compose/db.yml` and uses the job tree root as the build context
- **AND** it reads the project `.env` from `docker.compose/`

### Requirement: Persistent volume declarations use compose keys
A job's persistent volumes SHALL name Compose volume keys. A refusal SHALL list the accepted
keys and explain that resolved external names are not keys. External names with interpolation
SHALL be resolved by Compose before Docker volume creation.

#### Scenario: An interpolated external volume
- **WHEN** the job declares `target` and Compose names it `demo-target-${DEMO_CI_CHECKOUT:?}`
- **THEN** the runner creates the resolved volume name with persistent source labels
- **AND** declaring that resolved name instead of `target` reports the allowed keys
