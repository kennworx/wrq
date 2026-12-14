## MODIFIED Requirements
### Requirement: Versioned coordinator verbs
Each JSON request SHALL carry a protocol version and travel through docker --context HOST exec
-i CONTAINER wrq vm VERB. CONTAINER SHALL be the value of WRQ_RUNNER_CONTAINER when it is set and
not empty, else wrq-runner.

#### Scenario: Recover admission
- **WHEN** the coordinator restarts after committing admission
- **THEN** it observes the existing attempt without executing a second attempt

Incompatible versions SHALL be refused with the side and version to update. A single coordinator
SHALL commit queue, ledger, source and results through a storage trait, SQLite by default, with a
shared conformance suite for implementations. Protocol 4 SHALL carry sequenced level facts and
accept protocol 3 for one release. Protocol 2 SHALL be refused with an update diagnostic.

#### Scenario: Previous supported client
- **WHEN** a protocol-3 client reads a TLA job paused at its cap
- **THEN** the response carries Paused

#### Scenario: A second runner on one Docker host
- **WHEN** WRQ_RUNNER_CONTAINER names a container other than wrq-runner
- **THEN** the client executes wrq vm in that container

#### Scenario: Unsupported protocol
- **WHEN** a protocol-2 client sends a coordinator request
- **THEN** the coordinator refuses it with an update diagnostic
