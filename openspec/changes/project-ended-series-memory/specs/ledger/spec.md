## ADDED Requirements

### Requirement: Typed ended-attempt aggregate sample memory

The coordinator ledger SHALL preserve the exact aggregate memory byte count of every retained ended-attempt detail sample alongside its timestamp and CPU value by sample position. The internal typed exec-list candidate SHALL reconstruct those ordered samples without reading legacy payloads and preserve the distinction between an absent attempt and an empty series. Serving lists and wire representations SHALL remain unchanged.

#### Scenario: Schema-14 row awaits aggregate memory backfill

- **WHEN** schema 15 opens a ledger with a ready schema-14 row
- **THEN** the row stays ready for earlier readers and remains pending for the typed exec-list candidate until the bounded backfill commits its sample memory projection

#### Scenario: The retained record changes

- **WHEN** a payload edit or a legacy attempt ending invalidates a ready projection
- **THEN** the coordinator clears its detail rows and sample-memory readiness until backfill rebuilds them
