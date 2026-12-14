## ADDED Requirements

### Requirement: Declared CPUs fit actual room at a shared pool start

This rule supersedes the expected-use and startup peak admission checks. With `[admit_by_load]` enabled, each pool SHALL require a fresh load reading and SHALL compare the newcomer's declared CPUs to its actual room at admission. Actual room is `target_load_pct` of the pool's CPUs minus busy CPUs, startup reservations and staged borrower reservations, floored at zero. Busy CPUs are the larger of the 10- and 60-second means, at least the measured CPU use of ramping jobs covered by both windows. The pool SHALL add measured use from new starts and inbound borrowers to busy CPUs until both windows cover the confirmed entry. Reclaim SHALL preserve the attempt's original ramp age independently of placement confirmation. A measured job in its ramp SHALL reserve only the positive difference between declaration and measured use. A measurement SHALL require a fresh sample for every live container. Without a measurement, a starting job SHALL reserve its full declaration and an inbound borrower SHALL reserve its burst in the tests pool. A measured inbound borrower past its ramp SHALL add no reservation.

#### Scenario: Independent pools

- **WHEN** a job fits by declaration and actual room in one eligible pool, even though the other pool is braking or could only fit it by overbooking
- **THEN** the job starts in the pool that fits, if that pool's brake is off

#### Scenario: No pool has room

- **WHEN** neither pool can admit the job
- **THEN** with lending enabled, the job waits with its declared CPU demand, the best eligible pool and its actual room (or that room is unknown), and any separate pool blocker such as the brake or CPU-kind ineligibility. The reason does not repeat the room calculation.

#### Scenario: Idle tests pool with observed borrowers

- **GIVEN** a 16-CPU tests pool at 11% load, a measured ramp and two measured staged borrowers past their ramps, with 30 CPUs declared in all
- **WHEN** an 8-CPU job fits after accounting for the unmeasured part of the ramp
- **THEN** it starts in the tests pool, but waits if high measured borrower use leaves less than 8 CPUs of room

#### Scenario: Full-size job on an empty pool

- **WHEN** a pool has no running members or uncertain inbound moves, both fresh busy means are zero, and its brake is off
- **THEN** the job may start up to the pool's declared size even if its declaration exceeds the target
