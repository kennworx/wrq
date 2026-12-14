## ADDED Requirements
### Requirement: Acknowledge runner retention protection
Runners SHALL keep accepted checkpoint identities until the coordinator explicitly
retires them after final observation. A snapshot SHALL NOT retire starts it predates.
Explicit retirement SHALL permit expired checkpoint/input pruning.
Archive publication and pruning SHALL exclude each other while other attempts'
observation and cancellation remain available during a build.

#### Scenario: Retire an observed paused checkpoint
- **WHEN** a coordinator explicitly retires a paused checkpoint after resume succeeds or cancellation
- **THEN** historical checkpoint metadata does not prevent expired file pruning

#### Scenario: Stop another attempt during a build
- **WHEN** one start is building its image
- **THEN** another attempt can be observed and cancelled without waiting for the build
