## ADDED Requirements

### Requirement: An aging queue head reserves shared CPU room

With load admission enabled, the oldest eligible general-side job SHALL reserve its declared CPUs after waiting strictly longer than `reserve_after_secs` (default 600). Until then, ordinary priority and submission order SHALL apply. Once reserved, the job SHALL be considered ahead of jobs competing for its room regardless of priority. Ties in age SHALL be broken by priority and then submission order. Zero SHALL disable CPU reservations. Use durable submission time (or the current attempt's resume time), including before the first image check. A deferred provisional admission SHALL NOT discard this reservation. Jobs known to be blocked on image preparation SHALL NOT reserve CPU room; a job still needs an image-ready result to start. The reservation SHALL use the fitting route selected by ordinary placement when one exists; otherwise it SHALL retain the eligible pool last chosen or start with the eligible pool with the most actual room, preferring tests on a tie. If the first image check defers a fitting head, a later job MAY start in the other pool when the head's route still fits at grant and memory and log reserve cover both jobs. Otherwise, in every pool that can run the head, a later job SHALL leave at least the head's declared CPUs of actual room after charging its own declaration. If that check prevents a start, wrq SHALL consider other placements subject to the same check. A pool that cannot run the head SHALL not be held by the reservation. The reservation SHALL no longer apply once the head starts, is held, or can no longer fit in either pool.

#### Scenario: A stream of small jobs stops refilling actual room

- **WHEN** the ready 8-CPU head has waited 11 minutes at the default threshold, the 16-CPU tests pool has 8 CPUs declared and 5.6 CPUs of actual room, and no other pool can run the head
- **THEN** later 4-CPU jobs SHALL not join that pool, the head SHALL report `reserving: needs 8, best pool has 5.6 CPUs (tests pool)`, and each job otherwise able to start there SHALL report `held for <job> (waiting 11m)` without repeating pool accounting
- **AND** when the head otherwise qualifies and actual room reaches 8 CPUs, it SHALL start before the smaller jobs

#### Scenario: Lent fits during a first image check

- **WHEN** the 8-CPU head fits lent but is deferred for its first image check, tests has 5.7 CPUs of room and a later 2-CPU tests job fits without consuming the head's memory or log reserve
- **THEN** the later job SHALL be able to start while the head still fits lent, and the head's reason SHALL say it waits for its first image check
- **AND** if a fresh sample removes the lent fit before the grant, the later job SHALL NOT spend the head's reserved room

#### Scenario: CPU room is not enough to preserve a fitting head

- **WHEN** an 8-CPU head fits tests but is deferred for its first image check, lent has room for both CPU declarations, and a later 2-CPU job would leave too little memory or log reserve for the head
- **THEN** the later job SHALL NOT spend that shared room, even though its CPU grant would fit

#### Scenario: A holder leaves the queue

- **WHEN** the holder is granted admission or withdrawn
- **THEN** subsequent scans and wait reasons SHALL consider only the remaining eligible entries
- **AND** a new entry with the same job ID SHALL NOT inherit the removed entry's cached queue age or preferred pool

#### Scenario: A higher-priority stream meets the age threshold

- **WHEN** fresh higher-priority 4-CPU jobs arrive while a lower-priority 8-CPU job is waiting
- **THEN** at and before the threshold the higher-priority jobs SHALL be considered first
- **AND** after the threshold the older job SHALL reserve its room and start first when it fits, even if both could fit

#### Scenario: The aged head has not reached its first image check

- **WHEN** a coordinator restart leaves an aged unprobed 8-CPU head with 3.7 tests CPUs and 4.1 lent CPUs of actual room
- **THEN** neither pool SHALL start a later 4-CPU container job, regardless of its name or project
- **AND** when a pool reaches 8 CPUs, deferring the head for its image check SHALL NOT let a later start take that room

#### Scenario: An alternate placement remains available

- **WHEN** a later job can fit in a pool that cannot run the head, or can fit while leaving the head's declared CPUs available
- **THEN** the reservation SHALL not prevent the alternate placement

#### Scenario: Load swings between the pools

- **WHEN** the eligible pools alternate which has more actual room while the head still cannot start
- **THEN** neither pool SHALL refill at the expense of the head, and the retained reservation pool SHALL stay the same while eligible; the displayed room SHALL name the eligible pool with the most actual room now

#### Scenario: The reservation becomes impossible

- **WHEN** a capacity change means the head can no longer fit in either pool
- **THEN** the head SHALL stop reserving room and smaller fitting jobs SHALL be able to start
