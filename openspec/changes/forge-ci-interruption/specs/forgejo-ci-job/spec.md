## ADDED Requirements

### Requirement: Prove interruption handling for each forge adapter

Each forge adapter SHALL exercise running cancellation, loss of runner contact past the grace period, and runner restart in the e2e set against a real forge. It SHALL document what the forge and wrq each show, and what the operator should do if no safe task-scoped release or failure is available. wrq SHALL NOT overwrite a terminal forge result or apply a whole-run cancellation as a substitute for task settlement.

#### Scenario: Forge cancels a running task
- **WHEN** the forge cancels a task that its connected runner is executing
- **THEN** the test verifies termination and cleanup in wrq and the forge's cancelled conclusion

#### Scenario: The host does not return before the grace expires
- **WHEN** a running CI job ends `error: host lost`
- **THEN** the error directs the operator to check the workflow in the forge before rerunning it
- **AND** if no safe task-scoped release or failure is available, wrq leaves the forge unchanged and a late runner reply does not change the ended wrq job

#### Scenario: The runner restarts with work in flight
- **WHEN** wrq restarts during a running workflow step
- **THEN** it reconciles the existing attempt rather than starting another
- **AND** a readable forge conclusion remains authoritative; if no conclusion can be read after cleanup, the error retains any local interruption reason
