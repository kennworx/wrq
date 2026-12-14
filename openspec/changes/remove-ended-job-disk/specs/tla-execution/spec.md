## ADDED Requirements

### Requirement: Only a paused job keeps a checkpoint
The coordinator SHALL clear a job's checkpoint when the job ends in any outcome other than paused (or OOM
with a checkpoint, which pauses), and SHALL NOT name an ended job's checkpoint to a runner. A runner that
has been given the coordinator's references SHALL remove the snapshot of an ended attempt that they do not
name, unless the attempt is accepted and not yet retired.

#### Scenario: A job fails after a checkpoint
- **WHEN** an engine faults, a job fails or times out, or it is cancelled or passes, and a checkpoint was kept
- **THEN** the job holds no checkpoint, and the next archive sweep removes the snapshot

#### Scenario: A job pauses
- **WHEN** a job pauses at its cap
- **THEN** it keeps its checkpoint, and a sweep keeps the snapshot

#### Scenario: An older state
- **WHEN** an ended job still names a checkpoint from before this rule
- **THEN** the sweep removes that snapshot
