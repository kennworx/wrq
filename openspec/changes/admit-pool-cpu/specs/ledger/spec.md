## ADDED Requirements

### Requirement: Tests-pool counted CPU input

The ledger SHALL accept transient per-job counted CPU values in thousandths. When `admit_by_history.cpu` is enabled, it SHALL use these values for running tests-pool members and the newcomer when checking pool admission, and for a frozen pool job when checking its return. Observed values SHALL count at most the job's declared CPUs. Missing values SHALL count as declared CPUs. When the switch is disabled, the ledger SHALL count declared CPUs regardless of observations.

#### Scenario: Missing observation
- **GIVEN** a pool job has no counted CPU observation
- **WHEN** the ledger checks pool capacity
- **THEN** it counts the job's declared CPUs

#### Scenario: Pool job returns
- **GIVEN** CPU history admission is enabled and a frozen pool job has a counted CPU observation
- **WHEN** the ledger checks whether the job can return
- **THEN** it includes that observation and the counted CPUs of running pool members in the fit

#### Scenario: Failed removal
- **GIVEN** a running or waiting job has a counted CPU observation
- **WHEN** a removal for the other state fails
- **THEN** the observation remains available for the next fit

#### Scenario: Switch off
- **GIVEN** CPU history admission is disabled
- **WHEN** the ledger checks pool capacity
- **THEN** it counts each job at its declared CPUs even if observations exist

### Requirement: Local running pool CPU observations

Before local admission and thaw, the coordinator SHALL supply each running pool job's counted CPU use as the greater of measured demand and its highest aggregate live CPU reading in the configured live window, capped at the job's declared CPUs. Measured demand SHALL be the median of the selected CPU figure of up to the configured number of eligible attempts, capped at the job's declared CPUs. Eligible attempts ended passed, failed or oom; fewer than the configured minimum SHALL count at declared CPUs. Running CI jobs use the repository, workflow and job key known at admission; without that key they count at declared CPUs, but their live readings still count. If the metric store cannot be read, the job SHALL count at declared CPUs. Before local admission, the coordinator SHALL also supply waiting container and CI jobs' measured demand using the same history settings, eligibility, cap and fallback; CI jobs without a workflow key count as declared. Multi-host placement is outside this step.

#### Scenario: Live burst above history
- **GIVEN** a running pool job's recent highest aggregate CPU use exceeds its measured demand
- **WHEN** the coordinator refreshes the ledger's observations
- **THEN** the job counts at that live use, up to its declared CPUs

#### Scenario: Live burst above declaration
- **GIVEN** an 8-CPU running pool job has a live peak of 8.3 CPUs
- **WHEN** another 8-CPU job seeks admission to the 16-CPU pool
- **THEN** the running job counts as 8 CPUs and the two fit

#### Scenario: Too few eligible attempts
- **GIVEN** a running pool job has fewer eligible historical figures than the configured minimum
- **WHEN** the coordinator computes its measured demand
- **THEN** measured demand is its declared CPUs

### Requirement: Counted CPUs in the waiting reason

With `admit_by_history.cpu` enabled, a waiting tests-pool job's reason SHALL state the CPUs counted for it as `measured` with its declared CPUs, or as `declared` when they are equal, and the pool's free CPUs counted against its size. It SHALL do so whatever keeps the job waiting, including memory and a queue hold, not only the pool's CPUs. The waiting numbers SHALL carry those figures. With the switch disabled the reason SHALL be unchanged.

#### Scenario: Measured demand
- **GIVEN** the switch is on and a waiting pool job declares 8 CPUs with measured demand 1.9
- **WHEN** it waits because the pool's free CPUs are fewer
- **THEN** its reason says `needs 1.9 CPUs measured (8 declared)` and the free and total pool CPUs

#### Scenario: No history
- **GIVEN** the switch is on and a waiting pool job has no measured demand
- **WHEN** its reason is shown
- **THEN** it says `needs 8 CPUs declared`

#### Scenario: Waiting for memory
- **GIVEN** the switch is on and a waiting pool job fits the pool but not the free memory
- **WHEN** its reason is shown
- **THEN** it still says what was counted for the job and how many pool CPUs are free
