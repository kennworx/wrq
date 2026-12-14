## ADDED Requirements

### Requirement: Publish recovered exits before retention completes
During local coordinator recovery, a settled attempt whose cleanup succeeded SHALL be reflected in the ledger without waiting for the rest of startup maintenance. Startup recovery SHALL still prevent new admissions until reconciliation completes.

#### Scenario: Exit while the coordinator is offline
- **WHEN** a container exits while the coordinator is down and startup maintenance successfully settles and cleans up its attempt
- **THEN** the coordinator SHALL report the job's terminal outcome and stop its elapsed clock even if startup retention is still running
- **AND** the retained log SHALL be available under the existing retention policy
