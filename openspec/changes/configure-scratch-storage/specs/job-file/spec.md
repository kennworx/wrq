## MODIFIED Requirements

### Requirement: A job file lists named container jobs
The job file SHALL list jobs under `[jobs.<name>]`, each naming its `kind` and, for a container job, its
`cpus`, `memory`, `timeout`, `compose` file and `service`, and optionally `priority`, `command`,
`volumes`, `outputs`, `sidecars`, `env`, `platforms` and `scratch`. An unknown field SHALL be refused.
`scratch` SHALL be a boolean, defaulting to true; `scratch = false` records the job's opt-out.
Parsing this field does not itself redirect volumes.

#### Scenario: A job is read
- **WHEN** the file declares job `gate` with every field
- **THEN** the parsed job carries each value, memory in bytes and the timeout as a duration

#### Scenario: Scratch preference
- **WHEN** a container job omits `scratch` or sets `scratch = false`
- **THEN** its parsed preference is true or false respectively, without changing volume placement

#### Scenario: A misspelt field
- **WHEN** a job has `cpu = 4`
- **THEN** the file is refused, naming the unknown field
