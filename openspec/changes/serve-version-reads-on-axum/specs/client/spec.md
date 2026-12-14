## ADDED Requirements

### Requirement: Private generated client version reads

When the private replay backend is enabled, the coordinator SHALL also serve the generated `version` and `versions` operations. They SHALL share the legacy read implementations without waiting for the coordinator to process an operation.

#### Scenario: A client reads runner version information from either listener

- **WHEN** the client asks for the running version or the version inventory
- **THEN** both listeners serve the same status, stable headers and wire payload for the same state, including when inventory is absent or unreadable
- **AND** the private listener does its blocking reads off the executor with bounded capacity independent of replay admission.

#### Scenario: A client requests another unmigrated operation

- **WHEN** the private listener receives a request for a client operation not explicitly migrated to it
- **THEN** it does not route that operation to a handler.
