## ADDED Requirements

### Requirement: Private client status

When the private listener is enabled, the coordinator SHALL serve the generated `clientStatus` operation using the legacy listener's validation, live status and published-view fallback behavior, and compatible response encoding. The private listener SHALL bound status work off the executor independently of its published-read admission.

#### Scenario: Live status tick stalls

- **GIVEN** a live runner and a published snapshot are available
- **WHEN** a client requests status on the private listener and the tick does not reply within 250 ms
- **THEN** status is projected from the published snapshot using the same fallback as on the legacy listener.

#### Scenario: A delayed tick replies without the live fallback

- **GIVEN** a complete private status request has been admitted and the 250 ms fallback does not apply
- **WHEN** the tick replies after the ordinary private request deadline and the connection is still open
- **THEN** the private listener returns the status reply rather than closing the connection while waiting for the tick
- **AND** incomplete status requests and other operations keep their existing deadlines.

#### Scenario: Status admission is full

- **WHEN** all private status permits are held by requests whose work has not finished
- **THEN** a further status request receives 503 without waiting for a permit
- **AND** ordinary published reads can still proceed.
