## ADDED Requirements

### Requirement: Distinguish CI socket placements from attempts

The runner SHALL exclude its CI socket placement directory and legacy quarantined copies of it from attempt listing and quarantine diagnostics.

#### Scenario: A legacy runner quarantined the placement directory

- **WHEN** maintenance encounters a quarantined copy of the reserved `ci-sockets` directory
- **THEN** it does not list the directory as an attempt or report it as a quarantined attempt
- **AND** it sweeps the directory once no active socket, unsettled attempt or owned container references its placements
