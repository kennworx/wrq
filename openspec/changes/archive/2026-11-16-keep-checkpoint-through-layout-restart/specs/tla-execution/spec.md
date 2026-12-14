## MODIFIED Requirements

### Requirement: Pause at the running time cap
After its cap a TLA supervisor SHALL wait for the next complete checkpoint without
resizing. tlx SHALL wait at most eleven minutes from the cap's first observation
with a running engine, then stop using its latest verified snapshot and report its
identity and age, or an explicit error if none exists. Settlement SHALL release
CPUs and memory and retain the checkpoint on its host. A completed engine verdict
SHALL win over a pending pause.

#### Scenario: Cap reached
- **WHEN** the checker completes its next checkpoint after the cap
- **THEN** it stops, the job pauses, and its final queue probe is reported

#### Scenario: Layout restart
- **WHEN** tlx removes a completed checkpoint while widening its state layout
- **THEN** the supervisor retains its verified snapshot and waits within the grace for the next complete snapshot

#### Scenario: Grace exhausted
- **WHEN** the next tlx checkpoint does not arrive within the grace
- **THEN** the supervisor stops and reports which verified checkpoint was kept and its age, or explicitly reports that no complete checkpoint was retained

## ADDED Requirements

### Requirement: Verified tlx checkpoints
The supervisor SHALL hard-link each observed committed tlx checkpoint into an
attempt snapshot on the same filesystem and verify the complete file inventory,
sizes and identities before publication. It SHALL preserve the previous verified
snapshot until replacement succeeds. Settlement SHALL remain idempotent, and
explicit resume SHALL recover from the kept snapshot.

#### Scenario: Incomplete replacement
- **WHEN** checkpoint files disappear or change while the supervisor links them
- **THEN** the replacement is rejected and the previous verified snapshot stays selected

#### Scenario: Final directory publication
- **WHEN** tlx publishes its complete final checkpoint directory
- **THEN** the supervisor verifies and preserves it before stopping, independently of the completion log line
