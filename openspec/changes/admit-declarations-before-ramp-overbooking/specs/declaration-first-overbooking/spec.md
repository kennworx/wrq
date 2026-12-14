## ADDED Requirements

#1527 preserves declaration-first placement and the overbooking-only settling rules below, but supersedes the declaration-fit load-gate bypass, the fixed burst fill, and the historical demand and ramp accounting. The ramp lifecycle and overbooking-only guards still apply; see `check-declared-cpus-against-actual-room`.

### Requirement: Fill declared capacity before overbooking

With load-aware admission enabled, the ledger SHALL prefer a fit by declaration in either eligible shared pool to overbooking. It SHALL prefer tests when both pools fit by declaration or both admit by overbooking. A fit by declaration SHALL bypass the load gate and overbooking settling, but SHALL still obey other admission rules, including the brake.

#### Scenario: A burst fits both pools before overbooking

- **WHEN** four-CPU jobs arrive together on a host with 16 tests CPUs and 12 lent CPUs and no other admission constraint holds them
- **THEN** the first four SHALL join tests and the next three SHALL join lent without waiting for their ramps

### Requirement: Count the remaining ramp peak for overbooking

The load gate SHALL count each active ramp at the remaining clean profile's peak before the ramp cap, capped at its declaration. Missing ramp buckets or an absent remaining profile SHALL count at declaration. A newcomer's demand under the load gate SHALL be the larger of its expected CPU use and its clean profile peak before the ramp cap when available. Pending or recently confirmed starts SHALL retain separate reservations; measured busy load SHALL NOT be added to the sum of ramps already reflected in the sample.

#### Scenario: Startup lull precedes the compile peak

- **WHEN** 19 CPUs are declared on a 16-CPU pool at 24.7% busy, three four-CPU jobs are ramping at 0.414 CPUs toward four CPUs, and three more such jobs are waiting
- **THEN** none of the three SHALL overbook that pool (12 CPUs of ramp peaks plus a new four-CPU peak exceeds the 13.6-CPU target)

#### Scenario: A setup blip precedes a later compile

- **WHEN** the full clean profile's later-half median is exceeded by both a setup blip and a later compile phase before the ramp cap
- **THEN** the ledger SHALL NOT count the lull between those phases toward the two buckets that settle a ramp; the ramp cap SHALL still apply

#### Scenario: A startup lull rises to a steady compile

- **WHEN** a profile starts below its later-half median, then rises to that median without ever exceeding it
- **THEN** the ledger SHALL NOT count buckets before first reaching the median toward the two buckets that settle a ramp, and the ramp cap SHALL still apply

#### Scenario: A newcomer has a peak only after the ramp cap

- **WHEN** a newcomer's expected CPU use fits and its only higher usage is after the ramp cap
- **THEN** the late peak SHALL NOT prevent overbooking

#### Scenario: An overbooked ramp reaches its peak

- **WHEN** the prior start is confirmed, settling has passed, and its ramp peak has been observed
- **THEN** the normal load gate SHALL decide whether to admit again without waiting for ramp expiry

#### Scenario: A quiet window precedes a distant peak

- **WHEN** live use and the next minute are quiet but the remaining startup profile has a later peak above one quarter of the declaration
- **THEN** the ledger SHALL NOT release the ramp early
