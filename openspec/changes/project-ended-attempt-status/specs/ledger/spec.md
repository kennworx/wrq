## ADDED Requirements

### Requirement: Typed ended-attempt execution status

The coordinator ledger SHALL preserve the exact retained attempt values of `frozen`, `runner_instance`, `pause_requested` and `oom_reason` separately from the job-level fields. The internal typed exec-list candidate SHALL reconstruct them without reading legacy payloads. Serving lists and wire representations SHALL remain unchanged.

#### Scenario: Attempt status has optional text

- **WHEN** a ready ended job has a retained attempt
- **THEN** the candidate preserves both boolean values, distinguishes absent and empty text, and uses the legacy omission for an absent runner instance and null for an absent OOM reason
- **AND** a job without a retained attempt still has no attempt

#### Scenario: Attempt status projection is pending

- **WHEN** a schema-16 row is upgraded or a payload or legacy attempt ending invalidates its projection
- **THEN** the internal candidate remains pending until bounded backfill commits the new status facts and checksum
- **AND** migration does not invalidate earlier projections
