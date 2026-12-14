## ADDED Requirements

### Requirement: Private generated client lease renewal

When the private replay backend is enabled, the coordinator SHALL serve generated `clientLease` using the same authorization and renewal as the legacy listener. The private operation SHALL keep the existing request bounds and error precedence, and SHALL NOT log or persist the presented credential.

#### Scenario: The client submits a renewal

- **WHEN** the private listener receives a valid renewal or one with a missing or invalid credential, wrong scope, or a lease whose expiry has been settled
- **THEN** the status, stable headers and payload match the legacy renewal response and remain readable by existing clients
- **AND** the change to the lease deadline, if any, occurs once.

#### Scenario: The tick has not answered a renewal

- **WHEN** the private listener has accepted a renewal and the reply is lost
- **THEN** the coordinator still handles the accepted command once and releases its admission when the tick finishes handling it
- **AND** neither listener is used to retry the command automatically.

#### Scenario: Private renewal admission is full

- **WHEN** a renewal would exceed private renewal admission
- **THEN** the listener refuses it before enqueue, without waiting for capacity or blocking other operations.
