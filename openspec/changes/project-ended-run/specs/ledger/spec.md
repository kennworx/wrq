## ADDED Requirements

### Requirement: Exact retained run facts for ended exec-list comparison

The coordinator ledger SHALL preserve saved `Job.run` presence, ID, start and pause times, and spec and config hashes independently of attempt predicates or timestamps. The internal typed exec-list candidate SHALL reconstruct the public form without reading legacy payloads, including the default public run record when the saved record is absent. It SHALL omit resumed time. Serving lists and wire representations SHALL remain unchanged.

#### Scenario: Read a retained run without the payload

- **WHEN** a ready ended job has a saved run record
- **THEN** the typed candidate preserves its exact ID, times and hashes, including nullable fields, without exposing resumed time

#### Scenario: Upgrade an earlier ready ended job

- **WHEN** the ledger is upgraded before the bounded backfill projects the retained run facts
- **THEN** the row stays ready for earlier readers but is pending for the typed exec-list candidate

#### Scenario: Invalidate a ready ended job

- **WHEN** an edit invalidates the base projection
- **THEN** the run facts and their readiness marker are cleared until backfill refreshes them
