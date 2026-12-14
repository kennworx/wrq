## ADDED Requirements

### Requirement: Project exact ended-attempt overload freeze facts

Schema 13 SHALL add typed storage for `since_ms`, `total_ms`, `last_unfreeze_ms` and `control_revision`, preserving every unsigned 64-bit value and distinguishing an absent freeze record from a present record with default values. The migration SHALL leave earlier typed projections ready and SHALL NOT scan historical payloads.

#### Scenario: Reconstruct a ready freeze record without the payload

- **WHEN** bounded backfill has committed the overload-freeze facts and readiness checksum for an ended job
- **THEN** the typed exec-list candidate reconstructs their exact values and optional presence without reading the legacy payload

#### Scenario: Invalidate stale freeze facts

- **WHEN** the retained job payload or a legacy attempt ending is edited
- **THEN** the freeze projection becomes pending until refreshed, and the typed exec-list candidate does not return the pending row
