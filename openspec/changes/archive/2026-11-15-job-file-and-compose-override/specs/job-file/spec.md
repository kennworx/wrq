## ADDED Requirements

### Requirement: A job file lists named container jobs
The job file SHALL list jobs under `[jobs.<name>]`, each naming its `kind` and, for a container job, its
`cpus`, `memory`, `timeout`, `compose` file and `service`, and optionally `priority`, `command`,
`volumes`, `outputs` and `sidecars`. An unknown field SHALL be refused.

#### Scenario: A job is read
- **WHEN** the file declares job `gate` with every field
- **THEN** the parsed job carries each value, memory in bytes and the timeout as a duration

#### Scenario: A misspelt field
- **WHEN** a job has `cpu = 4`
- **THEN** the file is refused, naming the unknown field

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

#### Scenario: Longer than the cap
- **WHEN** a job declares 24h and the cap is 1h
- **THEN** it runs under 1h

### Requirement: The default job file is found up to the git root
The default job file `.wrq.toml` SHALL be the one in the current directory or the nearest parent, and
the search SHALL stop at the git root.

#### Scenario: In a parent
- **WHEN** the working directory is `/repo/a/b` and `/repo/a/.wrq.toml` exists
- **THEN** that file is found

### Requirement: Other kinds are listed but not run yet
A job of kind `tla` or `quint` SHALL be accepted in the file, and asking for it SHALL be an error saying
only container jobs can be run so far.

#### Scenario: A TLA job asked for
- **WHEN** `model` is a `tla` job
- **THEN** asking for `model` is refused, and the container jobs in the file still load
