## ADDED Requirements
### Requirement: Say recovering
The page SHALL show that the start is recovering, as a notice and not an error, while
`GET /api/status` reports `recovering`, and nothing of the kind once that is null.

#### Scenario: The start reconciles
- **WHEN** the service is checking its running jobs against Docker
- **THEN** the page shows how many it checks and that nothing new starts until it is done
