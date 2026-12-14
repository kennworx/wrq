## MODIFIED Requirements

### Requirement: Connection recovery
Clients SHALL retry a lost connection for the configured grace period and resume logs after the
last printed record, except when a Docker exec call reaches its deadline.

#### Scenario: Reconnect a foreground client
- **WHEN** the coordinator connection is lost without an exec deadline
- **THEN** the client reports reconnecting and retries for its configured grace period
- **AND** resumes after the last emitted log record without duplicates

#### Scenario: Docker exec reaches its call deadline
- **WHEN** a Docker exec call reaches its deadline without a reply
- **THEN** the client reports the exec deadline in one line and does not enter the reconnect window for that call
- **AND** retries once over the configured HTTP address for a supported read that does not require changing log cursor formats
- **AND** does not replay a mutation with unknown outcome
- **AND** kills the local Docker exec process group if it has not stopped one second after TERM

#### Scenario: A foreground wait reaches its exec deadline
- **WHEN** a foreground client's Docker exec wait reaches its deadline
- **THEN** the client reports the deadline without requesting cancellation
- **AND** the Job remains subject to its existing foreground lease
