## ADDED Requirements

### Requirement: Bounded level report
The report that rides on each observation of a TLA attempt SHALL hold at most the Store's per-run
cap of level rows, merging the oldest adjacent rows with the Store's merge, and SHALL name the
latest sequence the coordinator has stored.

#### Scenario: Long or resumed run
- **WHEN** the rows of earlier attempts and of the current attempt together exceed the cap
- **THEN** the report merges the oldest adjacent rows down to the cap
- **AND** every level stays covered and the sizes still add up

### Requirement: Acknowledged level facts
The coordinator SHALL send the last level fact sequence it stored for an attempt as `acknowledged`
in each request that observes the attempt, and the runner SHALL reply with only the facts after it.
A request without `acknowledged` means none, so protocol 4 still accepts protocol 3 and a peer that
ignores the field replays facts that the Store stores once.

#### Scenario: Observation after a restart
- **WHEN** the coordinator restarts after storing facts through sequence 3 of five the runner holds
- **THEN** its next request carries `acknowledged` 3 and the reply holds facts 4 and 5
- **AND** repeating that report stores nothing twice

#### Scenario: Nothing newer
- **WHEN** a reply holds no fact after the acknowledgement
- **THEN** the report keeps the series and latest sequence it already holds
