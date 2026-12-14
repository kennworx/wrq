## ADDED Requirements

### Requirement: A job in the tests pool is not pinned

The override of a job admitted into the tests pool SHALL give every service it limits the pool's ids as its `cpuset` and a hard `cpus` quota, reduced to the sidecar's cap if smaller. Admission counts the job's CPUs once. A pool share of other CPUs than the job's quota SHALL be refused.

#### Scenario: A sidecar without a cap

- **WHEN** a 4-CPU job with an uncapped sidecar is admitted into the tests pool of ids 16 to 31
- **THEN** both services have `cpuset: 16-31` and `cpus: 4`, and admission counts the job as 4 CPUs

#### Scenario: A saved admission with a retired mode

- **WHEN** the override is built from a saved pool share carrying the retired mode
- **THEN** it still sets the hard quota and does not generate `cpu_shares`
