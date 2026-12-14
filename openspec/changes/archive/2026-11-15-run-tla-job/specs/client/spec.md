## MODIFIED Requirements

### Requirement: Versioned coordinator verbs
Each JSON request SHALL carry a protocol version and travel through docker --context HOST exec
-i wrq-runner wrq vm VERB. Incompatible versions SHALL be refused with the side and version to
update. A single coordinator SHALL commit queue, ledger, source and results through a storage
trait, SQLite by default, with a shared conformance suite for implementations. Protocol 2 SHALL
carry the Unexpected TLA outcome. Responses to protocol-1 clients SHALL retain version 1 and
encode that outcome as Failed(1), preserving the previous wire representation.

#### Scenario: Recover admission
- **WHEN** the coordinator restarts after committing admission
- **THEN** it observes the existing attempt without executing a second attempt

#### Scenario: Previous-version client
- **WHEN** a protocol-1 client reads a TLA job with an unexpected result
- **THEN** the response uses version 1 and Failed(1), while protocol-2 clients receive Unexpected
