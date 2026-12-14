## ADDED Requirements

### Requirement: Typed ended-attempt steps

The coordinator ledger SHALL project retained ended-attempt steps into ordered typed rows preserving every timestamp, depth, name and status exactly. The internal typed exec-list candidate SHALL preserve the legacy distinction between an absent attempt and an attempt with no steps. Serving lists and wire representations SHALL remain unchanged.

#### Scenario: Schema-13 row awaits step backfill

- **WHEN** schema 14 opens a ledger with a ready schema-13 row
- **THEN** the row stays ready for earlier readers and is pending for the typed exec-list candidate until a bounded backfill transaction commits the step projection

#### Scenario: A retained job changes

- **WHEN** the payload or a legacy attempt ending invalidates a ready ended-job projection
- **THEN** the coordinator clears the step rows and their readiness until they are backfilled again
