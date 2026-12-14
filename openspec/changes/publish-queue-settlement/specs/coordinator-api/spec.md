## ADDED Requirements

### Requirement: Queue snapshot settlement
The coordinator SHALL publish a terminal transition from the Running list after its ledger change is durable, before continuing with unrelated pass work.

#### Scenario: Settlement during a slow forge poll
- **WHEN** a running job ends in the ledger while a forge poll is pending and the coordinator holds about 7,000 past jobs
- **THEN** the running list, `wrq queue status` and the page SHALL stop listing it as running within 10 seconds of the ledger end

#### Scenario: A job or replay read refreshes its state copy
- **WHEN** an ordinary job or replay request needs a fresh state copy
- **THEN** it SHALL NOT compute the run-history disk totals needed only by the configuration page
