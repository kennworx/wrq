## ADDED Requirements

### Requirement: Overload freeze

Host config SHALL support an off-by-default `freeze_on_overload` switch for the always-on tests pool. The `[overload_freeze]` settings SHALL default to a 30-second window, a 95% minimum mean CPU utilization, a 150% freeze threshold, and a 120% unfreeze threshold. The window and unfreeze threshold SHALL be positive, the utilization SHALL be in 1–100%, and the unfreeze threshold SHALL be lower than the freeze threshold.

#### Scenario: Tests pool overload

- **WHEN** mean live CPU use meets the utilization threshold and total running measured demand exceeds the freeze threshold
- **THEN** wrq freezes one eligible freeze-ready tests-pool job, the most recently started among the lowest priority
- **AND** unmarked jobs and Forgejo CI still contribute to demand but are not candidates

#### Scenario: Return capacity

- **WHEN** the measured demand including the most recently frozen job fits the unfreeze threshold, or no other tests-pool job is running
- **THEN** wrq unfreezes that job first
- **AND** while a freeze is pending or confirmed, no new job starts in the tests pool, including jobs staged there for the lent pool; reclaim waits rather than moving borrowers onto the frozen pool
- **AND** the frozen job keeps its memory reservation but leaves counted CPUs and measured demand

#### Scenario: A frozen job settles or resumes

- **WHEN** wrq freezes a container job
- **THEN** its timeout excludes frozen time, its drain entry remains, and frozen time is shown on its job page and in run figures
- **AND** the freeze is counted, cancellation remains available, and an exit failure within one minute after unfreeze is identified in the outcome line
