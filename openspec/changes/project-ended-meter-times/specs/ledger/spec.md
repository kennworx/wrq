## ADDED Requirements

### Requirement: Project exact ended-job meter timestamps

Schema 12 SHALL add nullable typed storage for the last-use and last-wait-observation timestamps and a nullable readiness checksum. It SHALL install without scanning existing history or changing the older projections or serving paths. A missing schema-12 checksum marks the meter timestamps pending even if older facts are ready.

#### Scenario: Backfill exact public timestamps
- **WHEN** a bounded backfill batch commits a job whose payload still matches
- **THEN** both public timestamps, including a recorded zero, are preserved exactly and become ready together

#### Scenario: Invalidate projected meter timestamps
- **WHEN** the payload or a legacy attempt of a ready row changes
- **THEN** both timestamps and their checksum are cleared until backfill republishes the projection
