## ADDED Requirements

### Requirement: Gate the runner's web checks

The CI gate SHALL run a `web` step in its container concurrently with the workspace checks. The runner image's web stage and the gate SHALL use the same recipe, Node version and frozen dependency lockfile for the web tests, type check and production bundle build.

#### Scenario: a broken web test

- **WHEN** a web test fails in the gate
- **THEN** the gate fails and its compact report names the failed test under `web`.
