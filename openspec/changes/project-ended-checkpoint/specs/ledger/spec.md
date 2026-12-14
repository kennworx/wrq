## ADDED Requirements

### Requirement: Exact retained checkpoint facts for ended exec-list comparison

The coordinator ledger SHALL preserve checkpoint presence, the exact attempt and recovery CPU count, and the optional recovery fingerprint and byte count. The internal typed exec-list candidate SHALL reconstruct those values without reading legacy payloads. An absent fingerprint or byte count SHALL remain distinct from zero. The computed `checkpoint_workers` SHALL remain independent of the retained checkpoint facts. Serving lists and wire representations SHALL remain unchanged.

#### Scenario: Read a checkpoint whose computed count is absent

- **WHEN** a ready ended job retains a checkpoint but has no computed `checkpoint_workers`
- **THEN** the candidate preserves that checkpoint and its recovery facts without adding a computed count

#### Scenario: Upgrade an earlier ready ended job

- **WHEN** the ledger is upgraded before bounded backfill projects the retained checkpoint facts
- **THEN** the row stays ready for earlier readers but is pending for the typed exec-list candidate

#### Scenario: Invalidate a ready ended job

- **WHEN** an edit invalidates the base projection
- **THEN** the checkpoint facts and their readiness marker are cleared until backfill refreshes them
