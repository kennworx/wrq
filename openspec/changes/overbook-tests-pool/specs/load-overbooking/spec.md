## ADDED Requirements

The later shared-pool placement, real-load reservation and declaration-first overbooking deltas supersede the startup accounting and pool ordering below.

### Requirement: Overbooking under low tests pool load

On a single host with a `limit` tests pool and `[admit_by_load]` enabled, the ledger SHALL allow admission beyond declared pool capacity only while the brake is off and both pool load averages are readable and strictly below `admit_below_load_pct` (default 70). Expected CPU use SHALL be the median of the last `cpu_history_attempts` eligible attempts' CPU medians with known `contended_share` strictly below `contention_max_share` (default 0.1), capped at declared CPUs. Fewer than `cpu_min_attempts` such attempts SHALL count at declared CPUs.

#### Scenario: CPU headroom fits expected use

- **WHEN** an overbooked admission is allowed by load and is not settling
- **THEN** it fits only if the newcomer’s expected CPU use is within `target_load_pct` (default 85) of pool capacity minus the greater of 10-second busy use and summed member demand, and minus the reservation for lent borrowers that may still use tests CPUs
- **AND** settled members count at measured CPU use (expected CPU use without a reading), while ramping members count at their clean usage profile peak from their current bucket (zero if pending) through 60 seconds ahead

#### Scenario: A job finishes ramping

- **WHEN** two consecutive profile steps at or below the median of the later half complete after the first above-median step, if any, or `ramp_max_secs` (default 300) elapses
- **THEN** the job counts as settled; a job without a usable clean profile counts at its declared CPUs until the cap elapses

#### Scenario: A second job waits for confirmation

- **WHEN** a job would otherwise overbook the pool while an overbooked start is pending
- **THEN** it waits with the reason `waiting for start confirmation`, without a countdown

#### Scenario: A second job waits for the ramp

- **WHEN** a job would otherwise overbook the pool while an overbooked member is still ramping
- **THEN** it waits with a reason giving the ramping job's name, CPU demand and time remaining

#### Scenario: A second job waits for settling

- **WHEN** a job would otherwise overbook the pool after the ramp but before `settle_secs` (default 30) has elapsed since the last overbooked start was confirmed
- **THEN** it waits with the reason `settling (N s)`; jobs within the pool's declared capacity are not delayed by settling

### Requirement: Lent pool load and admission

With `lend_tla_as_pool` and `[admit_by_load]` enabled, the lent pool SHALL use its own declared capacity, load, brake, pending starts and settling window. It SHALL subtract 10-second busy use and the expected use of pending and newly placed borrowers from its target. Profile ramps apply only to the tests pool, which SHALL be tried first. Load thresholds and clean CPU history rules are shared.

#### Scenario: Lent CPUs are busy or unavailable

- **WHEN** the tests pool cannot admit a job and the lent pool's load reaches the overbooking threshold
- **THEN** no job is admitted beyond declared lent capacity and the waiting reason identifies the applicable pool and obstacle
- **AND** if no ids are lent, the lent pool reports unknown load and admits nothing

#### Scenario: Idle TLA CPUs accept more work

- **WHEN** the tests pool cannot admit a job but the job's expected use fits the lent pool's headroom and its brake and settling permit overbooking
- **THEN** it joins the lent pool with its unchanged quota; settlement starts only once it is moved from the tests CPUs

#### Scenario: A model job reclaims overbooked CPUs

- **WHEN** a TLA or Quint job can reclaim CPUs held by borrowers under the existing reclaim rule
- **THEN** the borrowers move to the tests pool without stopping and the lent pool uses only its remaining ids for subsequent admissions

### Requirement: Visibility of tests pool overbooking

The waiting numbers and page SHALL show the pool's declared CPUs, the amount above the pool size, and the applicable load, headroom or settling reason. Stats SHALL report overbooked admissions and time spent overbooked over the sampled window.

#### Scenario: Headroom is insufficient

- **WHEN** a job needs more expected CPU than the available headroom
- **THEN** its waiting reason shows the CPUs needed and the available headroom
