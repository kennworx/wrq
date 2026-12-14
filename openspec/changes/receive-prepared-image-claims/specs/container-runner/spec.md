## ADDED Requirements

### Requirement: Receiver for claim-aware starts and reconciliation

Claimed start operations SHALL refuse a missing or stale claim before accepting a new attempt and distinguish that refusal from a lost reply. Existing start operations SHALL retain their behavior. Exact-token discard SHALL only release a Ready claim. A runner SHALL retire Ready claims on restart and preserve uncertain Starting claims. A retention request SHALL retire omitted Ready claims only within the acknowledged claim issuance coverage for that runner.

#### Scenario: A newer claim supersedes a discarded readiness reply

- **WHEN** a discard names an older token for an attempt
- **THEN** the current claim remains unchanged

#### Scenario: The runner issues a claim after the coverage snapshot

- **WHEN** the next retention request omits that claim
- **THEN** the claim remains Ready because it is outside the acknowledged coverage
