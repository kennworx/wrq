## ADDED Requirements

### Requirement: Shared pool admission uses the chosen pool

With lent-pool admission enabled, the ledger SHALL consider the tests pool first and then the lent pool, except that with load-aware admission a fit by declaration in either pool SHALL take precedence over overbooking (#1509). A container job, including a CI job when `lend_ci_as_pool` allows it, SHALL start directly on the pool that admits it. Both pools SHALL apply the same declaration, brake, load, burst, ramp and settling rules against their own capacity, readings and members. A reservation with uncertain container creation SHALL continue to protect its launch CPUs.

#### Scenario: CI and container jobs use idle TLA CPUs

- **WHEN** the tests pool cannot admit an opted-in CI job or a container job and the lent pool can admit them under its own rules
- **THEN** both start on lent CPUs without launching on tests CPUs first

#### Scenario: A blocked job does not reserve either pool

- **WHEN** an earlier CI job can join neither pool but a later container job fits the lent pool
- **THEN** the ledger admits the later job and reports the condition keeping the CI job queued

#### Scenario: The lent brake is independent

- **WHEN** tests-pool admission is braked and the lent pool can admit an eligible job
- **THEN** the tests brake does not delay that lent start

#### Scenario: Neither pool can admit

- **WHEN** a pending start, ramp, settle window, load or CPU capacity keeps a job out of both pools
- **THEN** the waiting reason identifies the impediment in each pool rather than substituting the unavailable start estimate

#### Scenario: Reclaim waits for startup to settle

- **WHEN** a model needs CPUs reserved by a lent borrower still starting
- **THEN** it waits for the start to settle and any necessary moves to succeed before taking those IDs
