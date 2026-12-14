## ADDED Requirements

### Requirement: Reserve burst CPU during overbooking
The ledger SHALL count jobs admitted beyond declared pool capacity at no less than the greater of the historical CPU burst (the 90th percentile of clean attempts' p90 CPU), half the declared CPUs, and the maximum remaining clean profile step. It SHALL cap this reservation at declared CPUs; measured member use may still exceed that reservation. If there are insufficient clean attempts, it SHALL reserve the declaration. The ledger SHALL keep the reservation after the ramp and settle window end.

#### Scenario: A low median hides a later burst
- **WHEN** the newcomer would overbook the pool and its burst does not fit available CPU under the load target
- **THEN** it stays queued and its headroom reason shows the reserved burst

#### Scenario: A ramp ends before a job's later peak
- **WHEN** the ledger checks another overbooking after a member's ramp and settle window end
- **THEN** it still counts the member's burst reservation, including any peak ahead in its profile

### Requirement: Guard large overbooked starts
An overbooked start declaring at least one third of its pool SHALL wait for earlier overbooked ramps in that pool to end and for both load windows to be under the load gate. A large borrower starting directly on lent CPUs SHALL fit the lent pool burst headroom and load gates, independent of the tests pool. A large borrower still staging on tests CPUs beyond declared tests capacity SHALL fit the tests pool burst headroom and load gates.

#### Scenario: A large borrower fits only on its destination CPUs
- **WHEN** the tests pool cannot admit a large borrower but the lent pool has room for its burst
- **THEN** it starts directly on the lent CPUs if the lent pool's other admission checks pass

#### Scenario: Pool load spikes after admission
- **WHEN** the pool's 10-second load reaches the hold level after an overbooked start while the 60-second average is still low
- **THEN** another overbooked start is blocked immediately
