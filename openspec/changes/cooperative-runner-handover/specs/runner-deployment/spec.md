## ADDED Requirements

### Requirement: Cooperative live reload attribution

A supervised runner SHALL atomically publish a versioned handover record with the launcher start token, child PID, unique handover ID, source and target before exec. The launcher SHALL accept each matching ID only once and use it to identify the target even after the child has exited. Startup reports SHALL match that ID to advance deadlines or establish readiness. The service SHALL retain the ordered handovers for the child lifetime so the launcher can catch up after missing an entire intermediate start.

#### Scenario: Target exits before its first report

- **WHEN** a ready predecessor publishes a handover and the target exits before the launcher next polls
- **THEN** the launcher gives up the target, not the predecessor, and selects again against the committed ledger schema

#### Scenario: A returning version has stale readiness

- **WHEN** an exec returns to a previously used version in the same process
- **THEN** readiness from the previous handover does not satisfy the new watch

#### Scenario: The predecessor cannot publish the record

- **WHEN** the predecessor cannot atomically publish its handover record
- **THEN** it does not exec the target, and the marker placed before drain prevents automatic restart from selecting that target

#### Scenario: Exec fails after publication

- **WHEN** the exec call returns an error
- **THEN** the predecessor records the target failure and supersedes the published record without losing the target identity before the launcher can observe it

### Requirement: Attributable version selection

The runner launcher and reload selection SHALL refuse a volume version whose executable or manifest resolves outside its own version directory. Ordinary live reload SHALL require the checked binary to advertise cooperative handover support.

#### Scenario: Discovering cooperative handover support

- **WHEN** the cooperative executable answers `wrq version --check`
- **THEN** its JSON includes `handover: true`, including when checking the launcher executable itself
- **AND** the running service includes `handover: true` in its local `version` reply only when started under a launcher that supports the record

#### Scenario: A target is legacy but compatible

- **WHEN** a target has a compatible protocol and schema but does not advertise cooperative handover
- **THEN** live reload refuses it before drain and directs the operator to a unit restart
- **AND** boot and fallback can still select the target under the launcher's deadlines

#### Scenario: A symlink escapes the version directory

- **WHEN** a version executable resolves into another directory
- **THEN** selection refuses that layout and reports why without marking another version failed
