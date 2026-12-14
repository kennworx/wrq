## ADDED Requirements

### Requirement: Exact retained resume options for ended exec-list comparison

The coordinator ledger SHALL preserve retained resume presence and exact nullable size independently of job-level or resolved values. The internal typed exec-list candidate SHALL reconstruct the resume with the existing typed timeout and memory without reading legacy payloads. Resume behavior, serving lists and wire representations SHALL remain unchanged.

#### Scenario: Distinguish an empty resume from an absent one

- **WHEN** ready ended jobs retain no resume, an empty resume, or resume options
- **THEN** the candidate preserves the exact distinction and all saved option values

#### Scenario: Upgrade an earlier ready ended job

- **WHEN** the ledger is upgraded before bounded backfill projects the retained resume facts
- **THEN** the row stays ready for earlier readers but is pending for the typed exec-list candidate

#### Scenario: Invalidate a ready ended job

- **WHEN** an edit invalidates the base projection
- **THEN** the new resume facts and their readiness marker are cleared until backfill refreshes them
