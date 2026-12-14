## ADDED Requirements

### Requirement: Load freeze protects the tests pool

With `admit_by_load.enabled`, the coordinator SHALL pause the eligible job that most recently joined the tests pool when avg10 reaches `hold_pressure_pct` and active declarations exceed capacity. Only freeze-ready members of tests are eligible, regardless of how they joined the pool. The coordinator SHALL retain memory reservations and wait for confirmation and a fresh load sample before pausing another job.

#### Scenario: Two overbooked admissions burst together

- **WHEN** avg10 is 95% and running declarations exceed the tests pool size
- **THEN** only the most recent freeze-ready member to join the tests pool is paused on that reading

#### Scenario: Reclaim adds a CI borrower to a full tests pool

- **WHEN** reclaim confirms the borrower's move and a fresh tests-pool reading reaches `hold_pressure_pct` while running declarations exceed capacity
- **THEN** the borrower is eligible for load freeze if it is freeze-ready
- **AND** the model's CPU grant neither waits for nor is undone by the freeze, and the CI cumulative limit still applies

#### Scenario: Load falls

- **WHEN** a fresh tests-pool avg10 window ends at or below `resume_pressure_pct`
- **THEN** the coordinator requests unpause of the last paused job before considering earlier freezes, even if its burst reservation would not fit the admission target
- **AND** the job page and tests-pool waiting reason show the load hold age when known and distinguish waiting for the thaw threshold from waiting for runner confirmation

#### Scenario: Tests pool held while the lent pool is idle

- **WHEN** a tests job is frozen, the tests pool is at 13.5% avg10, and an 8-CPU job waits with an idle 12-CPU lent pool
- **THEN** the coordinator requests thaw on that admission pass and can admit the waiting job directly to the lent pool without waiting for the thaw acknowledgement
- **AND** tests-pool starts wait until the runner confirms thaw and the tests pool counts the resumed job again

### Requirement: Pool hosts control their own load freezes

The coordinator SHALL apply the policy independently to each host's tests pool using a fresh reading from that host. It SHALL address the control to the owning runner and retain the hold until that runner confirms the requested state or settles the attempt. A missing or wrong-host reply SHALL NOT confirm a transition. A delayed control SHALL NOT override a newer accepted control for the same attempt.

#### Scenario: A hot host and an idle peer

- **WHEN** the hot host has freeze-ready members in its overbooked tests pool and the peer is idle
- **THEN** only the owning runner is asked to pause a job
- **AND** no further normal action is taken there until a matching observation and a load window ending after confirmation

#### Scenario: The host returns after the lost-contact grace

- **WHEN** the job has ended as `host lost` while it still owns a load hold
- **THEN** the coordinator retains that hold across restart and renewed host contact until the original runner instance reports cleanup or proves on recovery that the exact attempt has no record or containers. A replacement runner with the same host name SHALL NOT satisfy this proof
- **AND** the cleanup observation does not change the job's recorded outcome

### Requirement: Forgejo task containers can use load freeze

The runner SHALL pause and unpause the Forgejo task containers through CI container control, leaving one-job running. It SHALL count freeze time in run figures and exclude it from wrq's timeout. The owning host's `[forgejo].freeze_cap_secs` SHALL set the cumulative limit per CI attempt in positive whole seconds and default to 120. The job page SHALL explain the CI freeze limit and Forgejo's wall-clock timeout.

#### Scenario: CI freeze limit reached under pressure

- **WHEN** the owning runner reports that a Forgejo CI attempt accumulated its owning host's configured limit of load freeze
- **THEN** the coordinator requests thaw even under pressure and does not freeze that attempt again, even if the host's cap is later raised
