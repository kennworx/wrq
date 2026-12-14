## ADDED Requirements

### Requirement: Typed ended-attempt detail sample container memory

The coordinator ledger SHALL preserve each retained ended-attempt detail sample's keyed container memory, including the exact container key, optional runtime name and full unsigned memory counts. The internal typed exec-list candidate SHALL reconstruct the maps by sample position without reading legacy payloads. An omitted or empty legacy map SHALL remain empty and be omitted from the serialized candidate. Serving lists and wire representations SHALL remain unchanged.

#### Scenario: Schema-15 row awaits container memory backfill

- **WHEN** schema 16 opens a ledger with a ready schema-15 row
- **THEN** the row stays ready for earlier readers and remains pending for the typed exec-list candidate until the bounded backfill commits its container memory projection

#### Scenario: The retained record changes

- **WHEN** a payload edit or a legacy attempt ending invalidates a ready projection
- **THEN** the coordinator clears its container memory rows and readiness until backfill rebuilds them
