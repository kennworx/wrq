## ADDED Requirements

### Requirement: Bound startup charges by the grant time
A shared-pool start SHALL stop reserving the unmeasured portion of its declared CPUs at its ledger grant time plus `ramp_max_secs`, regardless of whether or when it is confirmed. Measured use SHALL still count. The deadline SHALL NOT alter pool load checks, settling, or the handling of uncertain borrower placement.

#### Scenario: Six starts remain unconfirmed on a quiet tests pool
- **GIVEN** six 2-CPU grants without start confirmations on a 16-CPU tests pool and both load windows at 5%
- **WHEN** the ledger scans at the grant deadline with fresh load and a ready 8-CPU head that fits all other rules
- **THEN** the six starts no longer reserve declared CPUs and the head is granted.
