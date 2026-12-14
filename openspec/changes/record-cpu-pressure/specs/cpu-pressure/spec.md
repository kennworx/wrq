## ADDED Requirements

### Requirement: Attempt CPU contention

Raw samples SHALL keep optional cumulative container CPU stall and interval host CPU stalled share. Settled run figures SHALL record the share of attempt time in which the attempt's own tests or lent pool reached `admit_by_history.contention_pool_load_pct` (default 90), or any container reached `contention_container_pct` (default 10). Both thresholds accept percentages from 0 to 100. Allocation samples SHALL associate the 10-second pool load with the attempts using that pool. Host pressure SHALL NOT contribute; `contention_host_pct` remains accepted but ignored with a diagnostic. Stored run figures SHALL remain unchanged.

#### Scenario: Half the attempt contended

- **WHEN** the attempt's pool or any container meets its threshold for half the attempt
- **THEN** the job detail reports `contended_share: 0.5`, even if multiple containers overlap

#### Scenario: Quiet pool despite host pressure

- **WHEN** a job's pool is at 35% load and host pressure is 40%, with no container pressure reading
- **THEN** `contended_share` is zero

#### Scenario: No usable contention data

- **WHEN** neither pool load nor container pressure is available for an attempt with run figures
- **THEN** `contended_share` is null and the job page says no contention data

### Requirement: Live host CPU pressure

The coordinator SHALL retain the latest host CPU pressure and expose it in `/api/hosts` and on the Hosts page.

#### Scenario: Runner reports live pressure

- **WHEN** the runner reports an updated reading
- **THEN** the host's `cpu_pressure` carries the latest `avg10`, `avg60` and `load1_per_cpu`

#### Scenario: Pressure not available

- **WHEN** the runner has no PSI data
- **THEN** the host's `cpu_pressure` is null
