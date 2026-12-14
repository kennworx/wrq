## ADDED Requirements

### Requirement: Typed ended-list and Stats facts

Ledger schema 10 SHALL retain the original full ended record and project the additional list and Stats facts into typed columns and ordered child tables.

#### Scenario: Resume projection after a restart

- **WHEN** backfill opens an upgraded ledger with pending ended jobs
- **THEN** it fills at most 64 jobs per transaction, without rewriting their payloads, and preserves committed work across reopening

#### Scenario: Edit the full record during backfill

- **WHEN** a legacy writer changes the payload before projection commits
- **THEN** the projection does not publish facts from the prior bytes, and a completed projection invalidated by an edit is eligible for backfill again
