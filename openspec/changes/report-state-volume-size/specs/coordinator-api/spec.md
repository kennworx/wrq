## ADDED Requirements

### Requirement: State volume size by host and kind
Each runner SHALL measure its state volume on a bounded interval outside the request loop,
limiting each kind by elapsed time, entry count and depth within an overall deadline. The host record SHALL optionally report
the logical bytes by kind: database, backups, attempts, archives and samples. If the scan cannot
finish, it SHALL mark the figures as partial.

#### Scenario: A runner reports a measurement
- **WHEN** the host record carries a state volume measurement from its runner
- **THEN** `wrq hosts` and the Hosts page identify incomplete kinds: a subtotal is partial, and a kind without a subtotal is unknown rather than zero

#### Scenario: A runner does not report a measurement
- **WHEN** an old runner omits the measurement, or the first scan has not finished
- **THEN** the host record omits the field and both views show unknown rather than zero

#### Scenario: An old client reads a measured host
- **WHEN** a host record includes a state volume measurement
- **THEN** a client from before the field was added can still decode the record
