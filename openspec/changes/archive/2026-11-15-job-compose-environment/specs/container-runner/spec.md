## ADDED Requirements

### Requirement: Compose receives the attempt's declared environment
Every Compose call for a job, including config resolution, create and start, SHALL receive its
declared environment as process variables, overriding inherited variables and the project `.env`.
Other Docker calls and other jobs SHALL NOT receive those variables. `WRQ_JOB_ID` SHALL contain
the attempt id, and the literal token `${WRQ_JOB_ID}` in declared values SHALL be replaced once
by that id; all other declared text SHALL remain literal.

Resolved values SHALL be saved atomically with the attempt before the first Compose call.
Recovery SHALL use those saved values even if the declaration changes; old attempts without
the field SHALL remain readable. Generated CPU and memory limits SHALL remain authoritative.
Compose failure diagnostics SHALL identify the action and environment names without raw command
output or values. Volume-creation errors SHALL likewise omit resolved names that may contain values.
Programs' own stdout/stderr SHALL remain unchanged.

#### Scenario: Ruex fixture uses declared variables
- **WHEN** a job declares the `RUEX_CI_*` variables needed by ruex's real `ci.yml`
- **THEN** Compose resolves its build args and external volume names using them
- **AND** the generated override still enforces the admitted resources for the service and sidecars

#### Scenario: Recovery and isolation
- **WHEN** the runner recovers an attempt after the job file's env changes
- **THEN** its Compose calls still use the saved values and original job id
- **AND** another job and a non-Compose Docker call do not inherit those values

#### Scenario: Compose prints a secret in a failure
- **WHEN** Compose fails with a diagnostic containing an interpolated declared value
- **THEN** the saved outcome reports the action and variable names without that diagnostic
