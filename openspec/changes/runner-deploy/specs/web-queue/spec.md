## ADDED Requirements

### Requirement: Show the running version

The page SHALL show, under its name, the version `GET /api/status` reports, and nothing where a runner reports none.

#### Scenario: A deployed version

- **WHEN** the runner runs `0.1.0-1763500000`
- **THEN** the header shows `v0.1.0-1763500000`
