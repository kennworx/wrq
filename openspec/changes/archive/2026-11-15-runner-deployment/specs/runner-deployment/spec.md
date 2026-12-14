## ADDED Requirements

### Requirement: Repeatable runner deployment
The repository SHALL provide a runner image and recipes to build, start and stop it on the configured Docker host, retaining state and config in named volumes.

#### Scenario: Upgrade the runner
- **WHEN** the operator builds the replacement image, finishes foreground jobs, then stops the runner and starts the new image
- **THEN** the stop drains in-flight calls, submitted sibling jobs remain running and the state volume is retained

#### Scenario: Existing container
- **WHEN** a container already uses the runner name
- **THEN** startup refuses before changing its configuration
