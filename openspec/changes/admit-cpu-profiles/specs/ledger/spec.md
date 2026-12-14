## ADDED Requirements

### Requirement: CPU profile pool admission

With `admit_by_history.cpu_profile` enabled, the ledger SHALL admit a waiting tests-pool or lent-pool job only if the sum of running jobs' key profiles from their elapsed times and the newcomer's profile from zero fits at each ten-second step through the configured horizon. At step zero each running job SHALL count at least its live peak over the configured live window, capped at its declared CPUs. A missing profile or bucket SHALL count at declared CPUs, and a position after the end of a profile SHALL use its last bucket. With the switch disabled the existing counted CPU rule SHALL remain unchanged. The coordinator SHALL refresh profiles and live observations for each candidate host before host-pool admission, using that host's settings.

#### Scenario: Staggered bursts
- **GIVEN** a running pool job is past its CPU burst and the newcomer's burst fits beside its later profile
- **WHEN** the ledger checks admission over the horizon
- **THEN** the newcomer is admitted

#### Scenario: Overlapping bursts
- **GIVEN** the profiles together exceed pool capacity at any horizon step
- **WHEN** the ledger checks admission
- **THEN** the newcomer waits

#### Scenario: Missing history
- **GIVEN** a job has no eligible key profile
- **WHEN** the ledger checks admission
- **THEN** the job counts at declared CPUs at every step

#### Scenario: Host-pool profile admission
- **GIVEN** a candidate host enables profile admission and has a running pool job past its burst
- **WHEN** the coordinator considers a waiting job for the host
- **THEN** its ledger checks their profiles using that host's settings
