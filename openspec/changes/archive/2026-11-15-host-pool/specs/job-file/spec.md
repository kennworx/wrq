## MODIFIED Requirements

### Requirement: A job file lists named container jobs
The job file SHALL list jobs under `[jobs.<name>]`, each naming its `kind` and, for a container job, its
`cpus`, `memory`, `timeout`, `compose` file and `service`, and optionally `priority`, `command`,
`volumes`, `outputs`, `sidecars`, `env` and `platforms`. An unknown field SHALL be refused.

#### Scenario: A job is read
- **WHEN** the file declares job `gate` with every field
- **THEN** the parsed job carries each value, memory in bytes and the timeout as a duration

#### Scenario: A misspelt field
- **WHEN** a job has `cpu = 4`
- **THEN** the file is refused, naming the unknown field

## ADDED Requirements

### Requirement: Container platforms are the submitter's compatibility contract
A container job MAY declare supported `platforms`, retained on its job and attempt.
The list SHALL be the submitter's compatibility contract for source builds,
private/local base images and sidecars. An absent list SHALL mean the pool's sole
platform; mixed pools SHALL require it. A list matching no host SHALL be refused
with the pool's platforms. Placement SHALL NOT inspect Compose or image metadata
or contact registries. TLA and Quint SHALL be unaffected.

#### Scenario: Mixed-platform pool without a list
- **WHEN** a container job omits platforms and the pool has amd64 and arm64 hosts
- **THEN** submission is refused naming platforms and both pool platforms

#### Scenario: Single platform preserves existing jobs
- **WHEN** a container job omits platforms in a pool of only linux/amd64 hosts
- **THEN** it means linux/amd64

#### Scenario: No compatible host
- **WHEN** a job lists only platforms absent from the pool
- **THEN** submission is refused with the pool's platforms
