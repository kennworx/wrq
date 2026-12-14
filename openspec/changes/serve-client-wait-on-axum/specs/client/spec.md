## ADDED Requirements

### Requirement: Private generated client wait

When the private replay backend is enabled, the coordinator SHALL serve generated `clientWait` through the same keyed job read and result projection as legacy wait. The private wait SHALL have admission separate from replay and ordinary reads and SHALL hold no execution thread, lock or blocking-work permit between observations.

#### Scenario: A client waits for a job

- **WHEN** a job is complete or changes phase during the wait
- **THEN** the operation returns without waiting out its 250 ms observation deadline
- **AND** the status, stable headers and payload preserve the legacy response and remain readable by existing clients.

#### Scenario: A publication does not change the job

- **WHEN** the job has no outcome and its phase stays the same
- **THEN** advisory publications do not restart the 250 ms deadline or cause a quiet reply before it
- **AND** a disconnect releases the parked subscription and admission without waiting for that deadline.
