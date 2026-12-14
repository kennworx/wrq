## ADDED Requirements

### Requirement: Hold running pool members at their historical CPU peak
The universal floor for running members is superseded by `bounded-load-reservations`. When that rule calls for the conservative burst check, the ledger SHALL reserve at least the clean historical CPU peak or the declaration when history is insufficient. Higher ramp forecasts and measured CPU readings SHALL still count. Staged reservations SHALL still be additive.

#### Scenario: A pool member is between heavy phases
- **WHEN** both pool load averages permit overbooking but the newcomer does not fit the headroom after the running members' peak floors count
- **THEN** the newcomer SHALL wait, and the reason SHALL show the running forecast sum and the newcomer's reservation

#### Scenario: A borrower is still staged
- **WHEN** a lent placement may still be on tests CPUs
- **THEN** its reservation SHALL be added after taking the greater of pool busy use and the tests members' forecast sum
