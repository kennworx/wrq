## MODIFIED Requirements

### Requirement: A container job may declare Compose variables
A container job MAY declare a string-valued `env` table, empty by default. Names SHALL match
`[A-Za-z_][A-Za-z0-9_]*` and SHALL NOT begin with `WRQ_` or `DOCKER_`, or equal `HOME` or `PATH`.
Docker client control variables SHALL be refused so the job cannot change the runner's endpoint,
configuration or executable selection. NUL values and non-string values SHALL be refused,
with only names in diagnostics. Debug output SHALL list names without values.

#### Scenario: Valid variables
- **WHEN** a job declares `env = { TAG = "v1", RUN = "${WRQ_JOB_ID}", EMPTY = "" }`
- **THEN** all three strings are retained for Compose, including the empty string

#### Scenario: Reserved or malformed declaration
- **WHEN** an env name has the `WRQ_` prefix, starts with a digit or contains punctuation,
  or a value is not a string without NUL
- **THEN** parsing refuses it without including its value

#### Scenario: A job attempts to redirect Docker
- **WHEN** env contains `DOCKER_HOST`, `DOCKER_CONTEXT`, another `DOCKER_*` name, `HOME` or `PATH`
- **THEN** parsing refuses the declaration by name before admission
