## ADDED Requirements

### Requirement: Opt-in pool load brake

The coordinator SHALL support `[admit_by_load]` on a single host with a `limit` tests pool. It SHALL default to disabled and validate `0 <= resume_pressure_pct < hold_pressure_pct <= 100`.

#### Scenario: Tests pool load rises then recedes

- **WHEN** the enabled tests pool's load `avg10` reaches the hold threshold
- **THEN** the brake engages and releases only when `avg10` is at or below resume and `avg60` is below hold, or load is unavailable or the switch is disabled

### Requirement: Admission during high pool load

The brake SHALL add no new admission path and SHALL NOT change any running job.

#### Scenario: An admission is checked under the brake

- **WHEN** the brake is engaged
- **THEN** no job joins the tests pool, and staged lent and exclusive admissions cannot take declarations over the host's configured job CPUs; direct lent starts use the lent brake instead; an otherwise fitting job held by the brake shows the current pool load and both thresholds

#### Scenario: Operator inspects Stats

- **WHEN** the operator views host allocation figures for a window with samples
- **THEN** Stats shows how long the brake held and how many admissions it held back over the sampled window
