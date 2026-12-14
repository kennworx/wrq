## ADDED Requirements
### Requirement: Start size from the run history
A TLA or Quint job that declares no size and is submitted without `--size` SHALL start at the
smallest size whose time cap is at least the running time of the last complete run of the same
project, job name and configuration in the run history, multiplied by the host's `history_factor`
(default 1), at the biggest size when no cap suffices, and at small when the history holds no
complete run. A run's running time SHALL include the time it ran before a pause. A declared size
SHALL win over the history and `--size` over both.

#### Scenario: Exactly at a cap
- **WHEN** the last complete run's running time times the factor equals the small cap
- **THEN** the job starts small, and one millisecond more starts it medium

#### Scenario: Only complete runs count
- **WHEN** the newest run of the job timed out and an older one completed
- **THEN** the older run's running time chooses the size

#### Scenario: Projects are separate
- **WHEN** another project has a long run of a job with the same name
- **THEN** it does not choose this project's size
