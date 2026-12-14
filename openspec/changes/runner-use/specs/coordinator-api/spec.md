## ADDED Requirements

### Requirement: Status carries what the runner uses

`GET /api/status` SHALL answer `usage`, the line that says what the runner process uses of its own, or null where `/proc` cannot be read, and the verb `version` SHALL answer the figures as `runner_usage`.

#### Scenario: Status of a Linux runner

- **WHEN** `GET /api/status` is requested of a runner on Linux
- **THEN** the answer has a `usage` that starts with `runner uses `
