## REMOVED Requirements

### Requirement: A CI job is never lent

**Reason**: Synchronized CI moves now allow opt-in borrowing.
**Migration**: The default is unchanged; `lend_ci_as_pool` enables CI borrowing on a single host with `lend_tla_as_pool` enabled.

## MODIFIED Requirements

### Requirement: Reclaim before a model job starts

When a waiting TLA or Quint job could start but for TLA ids that the lent pool holds, chosen in the queue order and with the skip-ahead rule of ordinary admission (no job is reclaimed for ahead of an earlier job that is blocked and not larger, or that could start as it is), the coordinator SHALL move every container of every borrower to the tests pool cpuset, including sidecars and CI task containers, and only then admit the job on its ids. A staged borrower needs no update if its launch IDs are in the target tests cpuset and no move to the lent pool has been attempted. A borrower SHALL never be stopped. The ids the job does not take SHALL stay in the lent pool for new borrowers. The ledger SHALL change only after every borrower has moved.

#### Scenario: A larger model does not reclaim past a smaller blocked one
- **GIVEN** a smaller model job waits for memory and a larger one behind it waits only for lent ids
- **WHEN** the coordinator ticks
- **THEN** no reclaim is made for the larger job

#### Scenario: Model job arrives while every TLA id is lent
- **GIVEN** a borrower holds every idle TLA id and a TLA job waits for two of them
- **WHEN** the coordinator ticks
- **THEN** the borrower's containers are updated to the tests pool's cpuset and the TLA job is admitted on its ids in the same tick

#### Scenario: Borrowers end up on the tests pool cpuset
- **GIVEN** a borrower with a main container and a sidecar
- **WHEN** a reclaim moves it
- **THEN** both containers have the tests pool as their cpuset and keep their quotas

#### Scenario: A container exited in between
- **GIVEN** a borrower's container exited after the plan and its update failed
- **WHEN** the coordinator checks its state
- **THEN** the container counts as moved and the reclaim goes on

### Requirement: Lent pool and moves are visible

The Hosts page SHALL show available lent IDs as one block even without borrowers, mark each borrower as lent pool, and say that CI uses the tests pool first and can borrow only when CI lending is enabled. Hosts SHALL identify a CI borrower by its job name and workflow when known. The job record SHALL carry the lent pool allocation and the latest successful reclaim or actual growth move with its time and destination IDs. The job page and `wrq status` SHALL show that allocation and move, including for CI jobs. Older jobs without a move record SHALL show no move.

#### Scenario: A borrower is reclaimed
- **WHEN** a borrower moves to the tests pool for a model job
- **THEN** its job page and `wrq status` name the time and destination IDs, and the borrower no longer holds a lent pool allocation

#### Scenario: A CI job is lent CPUs
- **WHEN** a running CI job holds a lent pool allocation
- **THEN** Hosts shows its job name and known workflow under the lent pool, and the job page and status distinguish its reservation from pending, confirmed or unknown placement

#### Scenario: A move is refused
- **WHEN** a borrower's CPU move fails and the resulting placement is not confirmed
- **THEN** the job page and status show placement as unknown and do not report the last successful move as current placement

#### Scenario: A reclaim leaves idle lent IDs
- **WHEN** the model job takes only some TLA IDs and no borrower remains
- **THEN** the remaining lent IDs appear as a pool with zero admitted

#### Scenario: An old job has no move record
- **WHEN** its job page is opened
- **THEN** no move is shown

## ADDED Requirements

### Requirement: CI borrows only when enabled

The host config SHALL accept `lend_ci_as_pool`, default false, and SHALL refuse enabling it without `lend_tla_as_pool`. An opted-in CI job SHALL try the tests pool first and then the lent pool, under the same rules as other borrowers, including each pool's load and burst reservations, pool memory, queue order and waiting reasons. When CI lending is off, a blocked CI job SHALL NOT prevent an ordinary container job from using the lent pool. The ledger SHALL keep its CI marker across restarts and restore missing markers for older queued CI jobs.

#### Scenario: Tests pool full, TLA ids idle
- **GIVEN** the tests pool cannot admit a CI job and the lent pool can
- **WHEN** both switches are on
- **THEN** the CI job joins the lent pool

#### Scenario: Only the lent pool can fit the CI job by declaration
- **GIVEN** admission is by declared CPUs or by load, and an opted-in CI job declares more CPUs than the tests pool has
- **WHEN** a running model leaves too few lent CPUs to admit the CI job
- **THEN** the CI job waits with lent capacity as its reason, even if the tests pool is empty, without replacing a more specific load or staging reason when one applies

#### Scenario: Lent load refuses a CI borrower
- **GIVEN** a CI job can only be admitted by overbooking the lent pool and its load is above the admission threshold
- **WHEN** the coordinator considers the job
- **THEN** the job waits with the lent pool load as its reason

#### Scenario: CI lending is off
- **GIVEN** the tests pool is full, TLA ids are idle and only `lend_tla_as_pool` is on
- **WHEN** a smaller CI job waits ahead of an ordinary container job
- **THEN** the ordinary container job joins the lent pool and the CI job keeps waiting for the tests pool

### Requirement: CI borrowers remain reclaimable

The coordinator SHALL include lent CI jobs in reclaim and growth. Reclaim SHALL use synchronized CI moves and SHALL NOT admit the model job until each borrower is confirmed on safe CPUs. Disabling `lend_ci_as_pool` SHALL stop new CI borrowers without changing running CI shares; they SHALL remain eligible for reclaim and growth until they leave the lent pool.

#### Scenario: CI lending is disabled with a CI borrower still running
- **GIVEN** a CI job is on lent CPUs
- **WHEN** CI lending is disabled and a model job needs those CPUs
- **THEN** no new CI job is lent CPUs and the model job waits for reclaim to move the CI borrower
