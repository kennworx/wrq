## MODIFIED Requirements

### Requirement: A job file lists named container jobs
The job file SHALL list jobs under `[jobs.<name>]`, each naming its `kind` and, for a container job, its
`cpus`, `memory`, `timeout`, `compose` file and `service`, and optionally `priority`, `command`,
`volumes`, `outputs`, `sidecars` and `env`. An unknown field SHALL be refused.

#### Scenario: A job is read
- **WHEN** the file declares job `gate` with every field
- **THEN** the parsed job carries each value, memory in bytes and the timeout as a duration

#### Scenario: A misspelt field
- **WHEN** a job has `cpu = 4`
- **THEN** the file is refused, naming the unknown field

## ADDED Requirements

### Requirement: A container job may declare Compose variables
A container job MAY declare a string-valued `env` table, empty by default. Names SHALL match
`[A-Za-z_][A-Za-z0-9_]*` and SHALL NOT begin with `WRQ_`. NUL values and non-string values SHALL
be refused, with only names in diagnostics. Debug output SHALL list names without values.

#### Scenario: Valid variables
- **WHEN** a job declares `env = { TAG = "v1", RUN = "${WRQ_JOB_ID}", EMPTY = "" }`
- **THEN** all three strings are retained for Compose, including the empty string

#### Scenario: Reserved or malformed declaration
- **WHEN** an env name has the `WRQ_` prefix, starts with a digit or contains punctuation,
  or a value is not a string without NUL
- **THEN** parsing refuses it without including its value
