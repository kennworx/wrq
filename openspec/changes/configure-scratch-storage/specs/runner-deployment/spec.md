## ADDED Requirements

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
