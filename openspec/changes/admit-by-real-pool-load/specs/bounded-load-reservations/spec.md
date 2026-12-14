## ADDED Requirements

#1527 supersedes the running-load formula, expected-use check and wait diagnostic below. The settled-job rule, overbooking threshold, brake and freeze rules remain in effect; see `check-declared-cpus-against-actual-room`.

### Requirement: Bound the running load reservation
For overbooking either shared pool, both busy averages SHALL be below the admission threshold and the newcomer's expected CPU use (clean median, or declaration without enough clean history) SHALL fit under the target. If its profile has a higher peak before the ramp cap, use that peak instead (#1509); peaks after the cap SHALL NOT raise the newcomer's demand. Count the larger of measured 10-second busy use and the sum of active ramps reflected in the sample. Pending starts, starts not yet reflected in the sample, and uncertain reclaims SHALL retain their separate reservations. Settled jobs SHALL contribute only through measured pool load. The brake and load freeze, including thaw, SHALL remain unchanged.

#### Scenario: Quiet pool after startup
- **WHEN** both busy averages allow overbooking and the newcomer fits measured headroom, but settled members have large past or upcoming peaks
- **THEN** the ledger SHALL admit the newcomer without reserving those peaks

#### Scenario: Startup uses headroom
- **WHEN** measured load and startup reservations already exceed the target, or the newcomer would exceed it
- **THEN** the ledger SHALL wait and report busy load, expected use, and either headroom or the excess reservation
