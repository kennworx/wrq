## ADDED Requirements

### Requirement: Observe load of each CPU pool

The runner SHALL read Linux per-CPU counters at least every two seconds. Each pool's load SHALL report the mean busy percentage of its current CPUs over the last 10 and 60 seconds, and the highest 10-second busy percentage among them. Idle and iowait SHALL NOT count as busy. A pool SHALL report unknown when any member has an unreadable or incomplete window, including a counter reset or wrap within that window.

#### Scenario: CPUs outside the pool do not affect its load

- **WHEN** two pool CPUs average 20% and 60% busy over the last 10 seconds and a reserved CPU averages 100%
- **THEN** the pool's 10-second average is 40% and its busiest CPU's 10-second average is 60%

#### Scenario: A CPU is unreadable

- **WHEN** any pool CPU has a missing or reset counter in a required window
- **THEN** the pool load is unknown and is not reported as zero

### Requirement: Publish and retain the pool load

The coordinator SHALL return each pool's reading or null from `/api/hosts`, and the Hosts page SHALL show it beside declared CPUs. The coordinator SHALL retain the reading with the five-second allocation samples. Older samples SHALL remain readable without a load. These measurements SHALL NOT change admission.

#### Scenario: A retained allocation predates load sampling

- **WHEN** the coordinator reads an allocation sample recorded before load sampling existed
- **THEN** the allocation figures are retained and the pool load is null
