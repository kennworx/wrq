## ADDED Requirements

### Requirement: Tests-pool memory admitted by counted use

With `admit_by_history.memory` enabled on a host with a tests pool, the ledger SHALL admit a container job into the pool while the counted memory of every running and frozen job, the job's own included, plus the overrun margin is at most the usable memory. The ledger SHALL accept transient per-job counted memory in MiB, cap it at the job's memory quota, and count a pool job without an observation at its quota. A running or frozen job outside the pool SHALL count at its memory quota. The overrun margin SHALL be the largest gap between the memory quota and the counted memory of a running or frozen pool job or of the job being admitted. A job that does not fit SHALL wait; no job SHALL be evicted. A TLA or Quint job's memory check, and that of a container job that does not join the pool, SHALL count every running job at its memory quota. With the switch disabled every check SHALL count memory quotas.

#### Scenario: Margin follows the largest gap
- **GIVEN** two running pool jobs with gaps of 30 GiB and 10 GiB between their quotas and their counted memory
- **WHEN** a job whose counted memory and the 30 GiB margin exceed the free memory waits, and the job with the 30 GiB gap ends
- **THEN** the margin drops to the next largest gap and the waiting job is admitted

#### Scenario: Gap of the job being admitted
- **GIVEN** a running pool job and a waiting one whose own gap is the largest
- **WHEN** the running job's counted memory plus the waiting job's quota exceeds the usable memory
- **THEN** the waiting job waits

#### Scenario: No history
- **GIVEN** a pool job has no counted memory observation
- **WHEN** the ledger checks memory
- **THEN** it counts the job's memory quota

#### Scenario: TLA memory is guaranteed
- **GIVEN** a running pool job counted well below its quota
- **WHEN** a TLA job's memory is checked
- **THEN** the running job counts at its quota

#### Scenario: Switch off
- **GIVEN** `admit_by_history.memory` is disabled
- **WHEN** the ledger checks a pool job's memory
- **THEN** it counts quotas even if observations exist

### Requirement: Local counted memory observations

Before local admission, the coordinator SHALL supply the counted memory of each waiting container job and each running or frozen pool job. Measured demand SHALL be the largest memory peak of up to the configured number of eligible attempts plus 10%, counting only figures whose memory peak sums the job's containers, at most the job's memory quota; fewer eligible attempts than the configured minimum, an unknown job identity or an unreadable metric store SHALL count at the quota. A running or frozen pool job SHALL count the greater of its measured demand and its highest aggregate memory reading in the configured live window, at most its quota. Multi-host placement is outside this step.

#### Scenario: Live use above history
- **GIVEN** a running pool job's recent memory reading exceeds its measured demand
- **WHEN** the coordinator refreshes the observations
- **THEN** the job counts at that reading, at most its quota

#### Scenario: Figures kept before the container sum
- **GIVEN** a job's stored figures took the largest container's memory peak alone
- **WHEN** the coordinator computes its measured demand
- **THEN** those figures do not count, the memory quota stands until the configured minimum of newer figures exist, and CPU history still uses them

#### Scenario: Too few eligible attempts
- **GIVEN** a job has fewer eligible figures than the configured minimum
- **WHEN** the coordinator computes its measured demand
- **THEN** measured demand is its memory quota

### Requirement: The overrun margin in the waiting reason

A waiting pool job that does not fit the usable memory by counted use SHALL say so in its reason, naming its counted memory, the overrun margin and the free memory, and its waiting numbers SHALL carry its declared memory and the margin.

#### Scenario: Waiting for the margin
- **GIVEN** the switch is on and a waiting pool job's counted memory fits the free memory but not with the margin
- **WHEN** its reason is shown
- **THEN** it names the counted memory and the overrun margin
