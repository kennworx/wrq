## ADDED Requirements

### Requirement: Privileged submission requires both consents
Submission SHALL inspect the uploaded Compose project's started services, following
`extends`, and accept a boolean `privileged: true` service only if the job file
declares `privileged = true` for that service AND host `allow_privileged` is true.
A refusal SHALL leave the queue unchanged and name the service and missing consent
or consents in one explicit line. Nonboolean Compose privilege SHALL be refused.
Unstarted services SHALL NOT require consent.

#### Scenario: Missing job declaration
- **WHEN** the host allows privilege but the privileged service lacks its declaration
- **THEN** submission refuses with one line naming the missing job-file declaration

#### Scenario: Missing host switch
- **WHEN** the service is declared privileged but the host switch is false
- **THEN** submission refuses with one line naming the missing host switch

#### Scenario: Both missing
- **WHEN** neither consent is present for a privileged service
- **THEN** submission refuses with one line naming both missing consents

#### Scenario: Both present
- **WHEN** the host allows privilege and the service is declared privileged
- **THEN** submission accepts it and generated CPU pinning, CPU and memory limits still apply

### Requirement: Resolve YAML merge defaults before privilege checks
YAML merge defaults SHALL be expanded before checking privilege; residual nested
service merge keys SHALL be refused with advice to use `extends`.

#### Scenario: A YAML merge declares privilege
- **WHEN** a service inherits `privileged: true` through a YAML merge default
- **THEN** the service requires both consents, just as a direct declaration does

### Requirement: Inheritance selectors are literal
Every `extends` file and service selector SHALL be a literal string without `$`.
Submission SHALL refuse interpolated or escaped-dollar selectors, including the
shorthand service form, before reading an inherited file or queueing the job.

#### Scenario: An interpolated file has a benign literal decoy
- **WHEN** `extends.file` is `${BASE}.yml`, the archive contains a benign literal
  `${BASE}.yml` and privileged `actual.yml`, and the job env sets `BASE = "actual"`
- **THEN** submission refuses the inheritance selector and leaves the queue unchanged
- **AND** providing both privilege consents does not permit the interpolated selector

### Requirement: Status identifies privileged services
Accepted privileged services SHALL be named in text and JSON status, including after
coordinator restart. Public status SHALL continue omitting the raw job declaration.
Documentation SHALL state plainly that a privileged container can step outside both
CPU and memory limits.

#### Scenario: Read privileged status
- **WHEN** an accepted privileged job is queued and the coordinator restarts
- **THEN** status still names its privileged services without exposing the raw job file
