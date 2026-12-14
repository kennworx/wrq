# runner-deployment Specification

## Purpose
Build and operate the runner on a Docker host while retaining its state across upgrades.
## Requirements
### Requirement: Scratch mount in the runner unit

When the host config sets `storage.scratch_dir`, `runner-up` SHALL add a same-path bind mount
of that directory to the runner's Quadlet. When absent it SHALL add no scratch mount. Applying a
changed mount requires regenerating the unit and restarting it; `runner-deploy` SHALL remain a
live executable switch and SHALL NOT change the mount. `runner-up` SHALL reject a path containing
colon, percent, backslash, double quote or a newline rather than put it in Quadlet volume syntax.
This mount alone SHALL NOT redirect volumes.

#### Scenario: Configured scratch path
- **WHEN** `runner-up` reads `scratch_dir = "/srv/ci/scratch"`
- **THEN** the generated unit mounts `/srv/ci/scratch` at the same path in the runner

#### Scenario: No scratch path
- **WHEN** the host config omits `scratch_dir`
- **THEN** the generated unit has no scratch mount

### Requirement: Repeatable runner deployment
The repository SHALL provide a runner image and recipes to build, start and stop it on the configured Docker host, retaining state and config in named volumes.

#### Scenario: Upgrade the runner
- **WHEN** the operator builds the replacement image, finishes foreground jobs, then stops the runner and starts the new image
- **THEN** the stop drains in-flight calls, submitted sibling jobs remain running and the state volume is retained

#### Scenario: Existing container
- **WHEN** a container already uses the runner name
- **THEN** startup refuses before changing its configuration
