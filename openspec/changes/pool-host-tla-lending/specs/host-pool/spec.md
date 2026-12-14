## ADDED Requirements

### Requirement: Host-local TLA CPU lending

The coordinator SHALL accept `lend_tla_as_pool = true` in a pool host config that otherwise meets the host config rules. A host's idle TLA IDs SHALL be lent only to jobs placed on that host, using that host's ledger and lending settings. Only the runner on the selected host SHALL move its borrowers. The coordinator SHALL confirm that borrowers no longer use and cannot reacquire the needed IDs before admitting or thawing a TLA or Quint job on those IDs.

A pending model freeze SHALL retain its CPU reservation until the owning runner confirms the pause or proves the attempt can no longer use the IDs. At host-loss expiry, the coordinator SHALL keep any reservation for TLA IDs an attempt may still use or acquire until the owning runner proves those IDs safe, independently of the public job outcome.

#### Scenario: One host enables lending

- **GIVEN** a pool has two hosts with full tests pools and idle TLA CPUs, but only one enables lending
- **WHEN** a container job that cannot borrow exclusively fits in the enabled host's lent pool
- **THEN** the coordinator can place it in that host's lent pool
- **AND** the disabled host does not lend IDs through a lent pool

#### Scenario: Model job starts on a host with borrowers

- **GIVEN** a TLA or Quint job could start on the selected host but for lent IDs
- **WHEN** it is ready to start
- **THEN** that host's runner moves its borrowers to the tests pool before the model job starts
- **AND** no borrower on another host is moved

#### Scenario: Model job starts on another host

- **GIVEN** the selected host has enough free IDs and another host has lent IDs with the same numbers
- **WHEN** the coordinator places a model job
- **THEN** the other host's borrowers neither move nor delay the model job

#### Scenario: Coordinator restarts during reclaim

- **WHEN** the coordinator sends a reclaim move to a pool host
- **THEN** the ledger already records that every borrower in the batch may be on tests CPUs
- **AND** restarting before a reply does not discard that uncertainty

#### Scenario: Runner cannot confirm a reclaim

- **WHEN** a move fails or its reply is lost
- **THEN** the model job cannot use the potentially occupied IDs until the affected host's runner confirms the move or the borrower is known to have ended

#### Scenario: The runner has not confirmed a model pause

- **GIVEN** a running TLA or Quint job has been asked to freeze
- **WHEN** its runner has not confirmed the pause, including if the request is delayed or fails
- **THEN** the host keeps the job's CPU reservation and does not lend those IDs
- **AND** those IDs become eligible for lending only once the runner confirms the pause or proves that the attempt can no longer use them

#### Scenario: A host reconnects after the grace period

- **GIVEN** a host loses contact while an attempt may still use or acquire reserved TLA IDs
- **WHEN** the grace period expires and the host reconnects without proof that the attempt can no longer use or acquire those IDs
- **THEN** the job is still ended as `error: host lost`, and the host cannot reuse the reserved IDs
- **AND** the owning runner's proof releases the reservation without changing the job's outcome

#### Scenario: A growth request arrives after reclaim

- **GIVEN** a runner acknowledged reclaim after an earlier growth request was delayed
- **WHEN** the delayed request reaches the runner
- **THEN** it does not move the borrower back onto the reclaimed IDs
