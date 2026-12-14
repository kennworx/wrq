## ADDED Requirements

### Requirement: Prepared Compose tags belong to one runner

The runner SHALL scope prepared Compose build tags to its persistent instance id and build key. This scope SHALL apply when building, checking readiness, creating containers, and evicting old build images. The runner SHALL NOT evict a legacy global tag through this path. Declared base image references SHALL remain unchanged.

#### Scenario: Same build key on two runners

- **WHEN** two runners on the same engine prepare the same Compose build key
- **THEN** each runner uses its own tag
- **AND** readiness and eviction by one runner do not use the other runner's tag