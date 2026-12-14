## ADDED Requirements

### Requirement: Placement lease model

The project SHALL check the placement lease protocol before implementing it.

#### Scenario: Check safety under loss and restart
- **WHEN** the short model suite runs
- **THEN** it typechecks and simulates the placement lease model with exclusive execution, bounded expiry enforcement, stale-report rejection, durable recovery and peer policy invariants

#### Scenario: Check lease boundaries with directed traces
- **WHEN** the short model suite runs
- **THEN** directed traces exercise the issued deadline plus grace, local-only retry after peer loss, and first receipt of a refreshed full offer rather than a lease-only update

#### Scenario: Check settlement
- **WHEN** the deep placement lease check runs
- **THEN** TLC checks that with progressing time, a stable origin, healed links and fair origin polling, an offered Job reaches exactly one terminal result
