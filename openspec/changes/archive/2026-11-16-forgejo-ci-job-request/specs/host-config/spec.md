## ADDED Requirements

### Requirement: Forgejo CI settings have defaults

A host config's `forgejo` table SHALL accept a CI priority, a CI cap, a grace period, the runner image, the registration file path and the config directory, and SHALL default each. The default priority SHALL be above the container and TLA defaults. A zero CI cap SHALL be refused. A config written before these fields existed SHALL still read.

#### Scenario: Only the required fields are given

- **WHEN** the `forgejo` table names repositories and a token file
- **THEN** the priority exceeds the container and TLA defaults and the cap and grace take their defaults

#### Scenario: A zero cap is refused

- **WHEN** the `forgejo` table sets `ci_cap = "0s"`
- **THEN** the config is refused
