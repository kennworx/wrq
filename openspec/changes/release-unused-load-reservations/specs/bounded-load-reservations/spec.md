## ADDED Requirements

### Requirement: Release a confirmed quiet ramp
The ledger SHALL release a confirmed ramp when a complete 60-second measured window across all live containers and the remaining clean profile before the ramp cap both peak at or below a quarter of declared CPUs. The remaining startup profile SHALL cover at least the next 60 seconds before the exact cap and SHALL NOT contain missing buckets (#1509). The ordinary ramp limit and independent settling interval SHALL still apply.

#### Scenario: Incomplete quiet evidence
- **WHEN** the most recent sample is quiet but a full quiet window or the quiet profile ahead is missing
- **THEN** the ledger SHALL NOT end the ramp early
