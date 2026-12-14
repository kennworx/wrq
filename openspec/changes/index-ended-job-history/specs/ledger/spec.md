## ADDED Requirements

### Requirement: Additive ended-job history projection

The ledger SHALL store typed ended-job list fields in covering indexes by project and outcome with end time. Legacy end times and memory byte counts above SQLite's signed integer maximum SHALL be capped only in the summary; the full record SHALL retain its original values. The schema step SHALL keep existing job IDs and full payloads unchanged, and SHALL NOT backfill history before the service opens its ledger. The coordinator SHALL backfill pending projections in bounded transactions outside the service loop. An edit of the full payload SHALL invalidate its projection until it is backfilled.

#### Scenario: Open and resume a schema-8 history

- **WHEN** the coordinator opens a schema-8 copy containing ended jobs
- **THEN** the schema step leaves their original payloads readable in the same table and defers projection
- **AND** a restart between batches preserves completed projections and resumes pending work

#### Scenario: Read the typed history

- **WHEN** a typed summary query selects a project or an outcome and an end-time range
- **THEN** it uses the matching index, returns only projected rows, and does not read their payloads
