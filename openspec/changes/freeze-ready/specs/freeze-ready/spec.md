## ADDED Requirements

### Requirement: Automatic freezes require explicit opt-in

Both automatic freeze policies SHALL consider only freeze-ready jobs. A container job SHALL be freeze-ready only if its job file declares `freeze = true`. A Forgejo job SHALL be freeze-ready only if its workflow job requests the bare `freeze-ready` `runs-on` label. A label equal to the host's configured `job_label` is routing only and SHALL NOT mark the job freeze-ready. The flag SHALL be saved with the job. The runner's default registration labels SHALL include `freeze-ready`. The host's legacy `[forgejo].freeze_ready` list SHALL still parse without affecting readiness. Forgejo jobs SHALL remain ineligible for overload freeze. The job and Hosts views SHALL show `freeze-ready` on marked jobs.

#### Scenario: No job opts in

- **WHEN** a tests pool meets its automatic freeze thresholds but no running member is freeze-ready
- **THEN** no job is frozen and a waiting reason for the pool includes `pool saturated, no freeze-ready job`
- **AND** the admission rules still apply

#### Scenario: Mixed readiness in a saturated pool

- **WHEN** the tests pool is overbooked and saturated and only one member is freeze-ready
- **THEN** only that member can be selected for load freeze, regardless of how it joined the tests pool

#### Scenario: Labelled Forgejo job under the older overload policy

- **WHEN** `freeze_on_overload` finds an overloaded tests pool containing a freeze-ready Forgejo job
- **THEN** that job contributes demand but cannot be selected for overload freeze

#### Scenario: Invalid Forgejo label

- **WHEN** a workflow job repeats `freeze-ready` or adds a suffix to it, and that label is not the configured `job_label`
- **THEN** wrq refuses the job with a duplicate or malformed `freeze-ready` label reason

#### Scenario: Existing routing label

- **WHEN** a workflow job includes `freeze-ready` or `freeze-ready-linux` solely to match the host's configured `job_label`
- **THEN** wrq still routes the job without marking it freeze-ready
