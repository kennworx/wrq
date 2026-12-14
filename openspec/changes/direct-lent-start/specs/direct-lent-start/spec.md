## ADDED Requirements

### Requirement: Direct admission of large container borrowers

With `lend_tla_as_pool` and `[admit_by_load]` enabled, a container job declaring at least one third of the tests pool that cannot join it SHALL start directly on the lent pool if the lent IDs, load, brake, burst headroom, and applicable overbooking settling rules permit. The tests pool's load gate and brake SHALL NOT constrain this fallback. Opted-in CI jobs SHALL keep staged admission.

#### Scenario: Idle lent CPUs, busy tests CPUs

- **GIVEN** 16 tests CPUs are fully declared at 74% load and 12 lent CPUs are available at 3% load
- **WHEN** an 8-CPU container job is admitted
- **THEN** its containers start on the lent CPUs

#### Scenario: The lent load gate holds

- **GIVEN** the tests pool cannot admit the job and the lent pool is above the admission threshold
- **WHEN** the job waits
- **THEN** the reason names the lent load gate and reports the job's CPU demand and the best eligible pool's measured room, without treating lendable IDs as room

#### Scenario: Reclaim during direct start

- **GIVEN** a direct lent start has not returned
- **WHEN** a model job needs its IDs to start or thaw
- **THEN** the model job waits for the start to return and all borrower containers to move off those IDs
- **AND** an indeterminate create retains its reservation until a verified host boot change and fresh cleanup of owned containers, even if attempt state is missing, and prevents a conflicting host CPU layout or fallback to an older ledger reader

#### Scenario: Model freeze is not confirmed

- **GIVEN** a running model has been asked to freeze
- **WHEN** the lent pool considers admitting a borrower or growing its cpuset
- **THEN** the model's CPUs remain unavailable to the lent pool until the runner confirms the freeze

#### Scenario: A frozen model must stop

- **GIVEN** a frozen model whose CPUs may be lent
- **WHEN** it is cancelled or stopped at its cap
- **THEN** the runner settles it and removes its paused containers without unpausing them
