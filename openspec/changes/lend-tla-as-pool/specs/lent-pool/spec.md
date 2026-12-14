## ADDED Requirements

### Requirement: Reclaim before a model job starts

When a waiting TLA or Quint job could start but for TLA ids that the lent pool holds, chosen in the queue order and with the skip-ahead rule of ordinary admission (no job is reclaimed for ahead of an earlier job that is blocked and not larger, or that could start as it is), the coordinator SHALL run `docker update --cpuset-cpus <tests pool cpuset>` on every container of every borrower, including sidecars (a CI job is never a borrower), and only then admit the job on its ids. A staged borrower needs no update if its launch IDs are in the target tests cpuset and no move to the lent pool has been attempted. A borrower SHALL never be stopped. The ids the job does not take SHALL stay in the lent pool for new borrowers. The ledger SHALL change only after every borrower has moved.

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

### Requirement: A failed move keeps the model job waiting

A borrower that cannot be moved for any reason other than its container having exited or gone SHALL keep the model job waiting with the reason as its waiting reason. A staged borrower SHALL start on the tests pool; only after start returns may the coordinator move a job that is still lent onto TLA CPUs. A direct lent start that has not returned or a legacy borrower whose start cpuset is not confirmed SHALL keep the model job waiting. The ledger SHALL be unchanged, so the job never starts on an id a borrower may still hold, and the next tick SHALL try again.

#### Scenario: Update refused
- **GIVEN** `docker update` fails for a running borrower container
- **WHEN** the coordinator ticks
- **THEN** the TLA job waits and its waiting reason names the borrower and the error

#### Scenario: Borrower ends
- **GIVEN** a growth move failed and is being retried
- **WHEN** the borrower ends
- **THEN** the retry stops

#### Scenario: Borrower still starting
- **GIVEN** a borrower was admitted and its start on the tests CPUs never returns
- **WHEN** a reclaim is planned
- **THEN** the TLA job is admitted without waiting for the start, even when maintenance is due, and the borrower stays on the tests CPUs

#### Scenario: A layout change would take away the launch CPUs
- **GIVEN** a staged borrower may still use its launch IDs, including after reclaim without a move
- **WHEN** a host config reload or restart would remove those IDs from the tests pool
- **THEN** the new layout is refused and the saved layout stays in force

### Requirement: Growth of the lent pool

When the lent pool grows because a TLA or Quint job ended, the coordinator SHALL add newly idle ids to each lent borrower's recorded cpuset only if those ids satisfy the same required core-kind check as at entry. With no required kind or no known topology, all newly idle ids are eligible. The coordinator SHALL save the ledger before updating the borrowers' containers. A move that fails part way may have left a container on the new ids, so the ledger SHALL NOT stay narrower: a model job that needs those ids SHALL reclaim the borrower first. A borrower whose containers could not be moved, because its start has not finished or an update was refused, SHALL be tried again on every later tick until it has moved; a restart moves each lent borrower once more.

#### Scenario: A model job ends
- **GIVEN** a borrower holds the two idle TLA ids beside a running TLA job
- **WHEN** the TLA job ends
- **THEN** the borrower's containers are updated to all four TLA ids if all are eligible

#### Scenario: A newly idle id has the wrong kind
- **GIVEN** a borrower requires performance cores and holds a performance id while a model job holds an efficiency id on a known hybrid host
- **WHEN** the model job ends
- **THEN** the efficiency id remains idle and the borrower's recorded cpuset is unchanged

#### Scenario: Crash after an update
- **GIVEN** the coordinator stops after a borrower's containers were updated
- **WHEN** it restarts from its saved state
- **THEN** the saved ledger already names the wider cpuset, so no model job is admitted on those ids without a reclaim

#### Scenario: Growth fails part way
- **GIVEN** a growth whose update of one container fails
- **WHEN** a model job needing the new ids waits
- **THEN** it is not admitted without a reclaim of that borrower

### Requirement: A CI job is never lent

A CI job SHALL never be admitted to the lent pool: it waits for the tests pool or its own CPUs even while TLA ids are idle, so the containers its workflow creates later never run on ids a reclaim hands to a model job. The mark SHALL survive a restart and be restored for old queued CI jobs. An earlier blocked CI job SHALL NOT prevent an ordinary container job from using the lent pool. Lending to CI is a separate change.

#### Scenario: Tests pool full, TLA ids idle
- **GIVEN** the tests pool is full, TLA ids are idle and `lend_tla_as_pool` is on
- **WHEN** a smaller CI job waits ahead of an ordinary container job
- **THEN** the container job is admitted to the lent pool and the CI job keeps waiting for the tests pool

### Requirement: Switching the lending off

With `lend_tla_as_pool` off, the ledger SHALL admit no new borrower onto TLA ids. Borrowers already running SHALL stay in the lent pool until they end, SHALL be reclaimed for an arriving TLA or Quint job as when the switch is on, and SHALL grow when the lent pool grows. Nothing SHALL be moved when the config is reloaded.

#### Scenario: Switch off with a borrower running
- **GIVEN** a borrower runs on TLA ids and the switch is turned off
- **WHEN** a new pool job waits and a TLA job arrives
- **THEN** the new job is not placed on TLA ids and the TLA job reclaims the borrower's ids before it starts

### Requirement: Reclaims are counted

The ledger SHALL count each applied reclaim and each failed attempt (including retries) and keep both counts across restarts; Stats SHALL report the window changes as `reclaims` and `failed_reclaims`.

#### Scenario: One reclaim
- **WHEN** a reclaim is applied
- **THEN** the host's `reclaims` figure rises by one

#### Scenario: One failed attempt
- **WHEN** a reclaim fails to move a borrower
- **THEN** the host's `failed_reclaims` figure rises by one

### Requirement: Lent pool and moves are visible

The Hosts page SHALL show available lent IDs as one block even without borrowers, mark each borrower as lent pool, and say CI jobs use the tests pool or wait. A job's latest successful reclaim or actual growth move SHALL retain its time and destination IDs and appear on its job page; older jobs without a move record SHALL show no move.

#### Scenario: A borrower is reclaimed
- **WHEN** a borrower moves to the tests pool for a model job
- **THEN** its job page names the time and destination IDs

#### Scenario: A reclaim leaves idle lent IDs
- **WHEN** the model job takes only some TLA IDs and no borrower remains
- **THEN** the remaining lent IDs appear as a pool with zero admitted

#### Scenario: An old job has no move record
- **WHEN** its job page is opened
- **THEN** no move is shown
