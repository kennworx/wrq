# job-file Specification

## Purpose
Define the named jobs in a project's job file, including their kinds and declared resources,
and validate the fields used to submit them.
## Requirements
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
- **THEN** the file is refused, naming the unknown field and suggesting checking the spelling or updating the wrq client if the field is newer

### Requirement: Container platforms are the submitter's compatibility contract
The job file SHALL allow a container job to declare supported `platforms`, retained on its job and attempt.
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

### Requirement: A job declares its CPUs, memory and timeout
A container job without `cpus`, `memory` or `timeout`, or with `cpus = 0`, SHALL be refused with an error
naming the field by its path in the file. The same holds for a sidecar's `cpus` and `memory`.

#### Scenario: Missing timeout
- **WHEN** job `gate` has no `timeout`
- **THEN** the error names `jobs.gate.timeout`

### Requirement: Memory sizes and timeouts are strict
A memory size SHALL be a whole number and a unit (`b`, `k`, `m`, `g`, `t`, optionally with `b` or `ib`),
in powers of 1024. A timeout SHALL be whole numbers each with a unit `s`, `m`, `h` or `d`. A zero, an
unknown unit or an overflow SHALL be refused.

#### Scenario: Compound timeout
- **WHEN** a timeout is `1h30m`
- **THEN** it is 90 minutes

### Requirement: A job's resources are the sum of its services'
The CPUs and memory a job asks of a host SHALL be its service's plus every sidecar's.

#### Scenario: A job with a database
- **WHEN** the job has 4 CPUs and 8g and a sidecar has 2 CPUs and 4g
- **THEN** the job asks for 6 CPUs and 12g

### Requirement: A host cap clamps the timeout
The timeout a job runs under SHALL be the smaller of its declared timeout and the host cap.
An image build happens before admission and SHALL NOT count toward this timeout. The job stays
Queued with reason `building image` and holds no job CPUs or memory. The host's `[build] cpus`
and `memory` (defaults 4 CPUs and 8 GiB) limit the build; a timer never stops it. A stuck build
reports `no output for N` for operator action. Cancelling a waiting job leaves the build running
for the next job with that key. Jobs sharing a build all end with `image build failed:` and its
last 50 available lines if it fails. `wrq wait` and the job page show the live, retained `build:` log.

#### Scenario: Longer than the cap
- **WHEN** a job declares 24h and the cap is 1h
- **THEN** it runs under 1h

### Requirement: The default job file is found up to the git root
The default job file `.wrq.toml` SHALL be the one in the current directory or the nearest parent, and
the search SHALL stop at the git root.

#### Scenario: In a parent
- **WHEN** the working directory is `/repo/a/b` and `/repo/a/.wrq.toml` exists
- **THEN** that file is found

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

### Requirement: Model-checking declarations
TLA and Quint declarations SHALL be checked and available for submission, while the container-only accessor SHALL refuse them. A Quint declaration SHALL name a `.qnt` model, main module, init, step and invariants, and MAY name a temporal property, state constraint, engine, size, timeout, priority and `must_fail`. The engine SHALL default to tlx. The expected property SHALL be one of its declared invariants or its temporal property; without `must_fail` every check must pass.

#### Scenario: A TLA job asked for
- **WHEN** `model` is a valid `tla` job
- **THEN** its TLA declaration is available and the container jobs still load

#### Scenario: A Quint job with an expected violation
- **WHEN** `must_fail` names a declared invariant
- **THEN** the Quint declaration retains that expectation for settlement and identity

#### Scenario: An undeclared expected property
- **WHEN** `must_fail` names neither a declared invariant nor the temporal property
- **THEN** the job file is refused
