## ADDED Requirements

### Requirement: Freeze, unfreeze and pause an attempt

The runner SHALL pause an attempt's containers on request and run them again on request; each SHALL
be idempotent and leave an ended attempt unchanged, and the attempt SHALL record whether it is
frozen. A stop SHALL run paused containers first. The runner SHALL deliver a pause request to a TLA
or Quint supervisor, which SHALL treat it as a cap that is already reached: the engine stops at its
next complete checkpoint and the attempt ends `paused` with that checkpoint and the reason
`paused on request`.

#### Scenario: Freeze and unfreeze
- **WHEN** a running attempt is frozen
- **THEN** its container is paused and stays so across polls
- **AND** after an unfreeze it runs again
- **AND** cancelling a frozen attempt ends it `cancelled` with no labelled resources left

#### Scenario: Pause at the next checkpoint
- **WHEN** a pause is requested while the engine runs
- **THEN** the supervisor stops it at the next complete checkpoint, without waiting for its cap
