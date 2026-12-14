## ADDED Requirements

### Requirement: Refuse includes that cannot be validated
Compose files containing `include` SHALL be refused explicitly until included services,
resources and mounts can be validated. The runner SHALL NOT silently accept unvalidated includes.

#### Scenario: An included compose file
- **WHEN** a compose file declares `include` in short or long form
- **THEN** validation fails with an error naming `include`
