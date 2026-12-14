## ADDED Requirements

### Requirement: Inspect runner updates

The coordinator SHALL serve `/updates` from its navigation. The page SHALL show the running version (commit, build time and uptime when known), the most recently checked head and gate or the check failure, the schema comparison when known, and update hold and read-only autoupdate status. It SHALL show active or latest failed builds with elapsed time, reason and the Job log when available, and recent history with one row per version including its trigger, build and apply timing, outcome, and predecessor when known.

#### Scenario: Build fails

- **WHEN** the latest build fails
- **THEN** the page shows the failure reason without saying the version applied
- **AND** it links to the build Job log when a Job exists

### Requirement: Apply from the Update button

The page SHALL use the existing update verbs for checking, holding, unholding, building and applying. A build started by the Update button SHALL verify that the server's checked gate-green head is the commit shown by the page. The page SHALL only proceed to apply the exact staged version, and SHALL require explicit confirmation if it changes the ledger schema.

#### Scenario: Branch head changed

- **WHEN** the head changes between display and the build request
- **THEN** the server refuses to build the unexpected head on that request

#### Scenario: Staged version changes the schema

- **WHEN** the requested build publishes a staged version with a different ledger schema
- **THEN** the page offers confirmation for that version and makes no apply request before confirmation
