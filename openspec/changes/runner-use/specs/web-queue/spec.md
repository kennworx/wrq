## ADDED Requirements

### Requirement: The Hosts page says what the runner uses

The Hosts page SHALL end with the line `GET /api/status` gives as `usage`, and show nothing there when it is null.

#### Scenario: A runner that reports its use

- **WHEN** the status answers `runner uses 52.3 MiB and 1.2% CPU averaged over 3h 12m`
- **THEN** the Hosts page ends with that line
