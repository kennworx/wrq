## ADDED Requirements

### Requirement: Report current host state on jobs

The coordinator SHALL include an assigned host's current `up`, `silent` or `down` state in each
status and ls job record. An unassigned job SHALL have no host state.

#### Scenario: A host changes state

- **WHEN** an assigned host changes from up to silent and then down
- **THEN** subsequent status and ls records report its current state at each transition
