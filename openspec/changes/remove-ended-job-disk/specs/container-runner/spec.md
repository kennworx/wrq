## ADDED Requirements

### Requirement: An ended model check leaves no engine state
When the runner cleans up an ended TLA or Quint attempt it SHALL remove the directories inside the
attempt's copied `outputs/state` (the engine's scratch, recovery and emitted-model directories) and keep
the regular files there (engine log, facts, series). The runner SHALL repeat this for every ended attempt
in maintenance. An attempt that is not a model check, or is not ended, SHALL keep its outputs.

#### Scenario: A model check ends
- **WHEN** a TLA attempt ends and its containers are cleaned up
- **THEN** its `outputs/state` holds no directory and still holds its facts and engine log

#### Scenario: An attempt ended before this ran
- **WHEN** maintenance meets an ended, cleaned model-check attempt whose copied state still has directories
- **THEN** it removes them

#### Scenario: A container job
- **WHEN** a container job ends
- **THEN** its declared outputs stay until the attempt's retention expires
