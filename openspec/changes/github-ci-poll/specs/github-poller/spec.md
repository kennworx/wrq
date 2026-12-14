## ADDED Requirements

### Requirement: Read-only GitHub Actions discovery
The system SHALL read queued runs and their queued jobs for explicitly configured repositories, without registering runners. It SHALL collect repository, actor, event, branch and commit data and display metadata before launch is possible.

#### Scenario: Conditional pagination
- **WHEN** the API provides a next page and later returns 304 for a previously read page
- **THEN** the poll follows the next link within the configured API and uses the cached representation of the unchanged page, even if a later request in the earlier poll failed

#### Scenario: API rate limit
- **WHEN** the API reports a primary or secondary limit or sends a retry delay
- **THEN** the poller sends no further request until the retry deadline, waiting at least one minute for a secondary limit without a supplied delay or exhausted primary window

#### Scenario: Explicit diagnostics
- **WHEN** an operator runs `wrq github check` with a GitHub table for explicit repositories and a private token file
- **THEN** the command prints queued jobs, labels and configured sizes or the reason a job does not match, without starting a job
