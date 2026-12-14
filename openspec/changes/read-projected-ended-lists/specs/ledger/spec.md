## ADDED Requirements

### Requirement: Read projected ended jobs for the HTTP client list

The HTTP client list SHALL read ready ended jobs from the typed projection without reading their legacy payload. It SHALL merge pending ended jobs read through the legacy path in the same SQLite read snapshot. The HTTP client list SHALL omit the optional `original_selection` field for
all ended jobs, including pending jobs.

#### Scenario: List during backfill

- **WHEN** the ledger has both ready and pending ended jobs
- **THEN** the HTTP client list preserves the fields the older client requires and the same order and continuation as before backfill

### Requirement: Read projected ended jobs for the page list

`GET /api/jobs` SHALL read ready ended jobs from the typed projection without selecting their legacy payload, and merge pending ended jobs read through the legacy path in the same SQLite read snapshot. Ended page rows SHALL omit `original_selection`.

#### Scenario: Page through history during backfill

- **WHEN** a page list request matches both ready and pending ended jobs
- **THEN** it preserves the legacy fields, filters, order and continuation for the combined rows

### Requirement: Read projected ended jobs for Stats

`GET /api/stats` SHALL use the typed projection for ready ended jobs without selecting their legacy payload. It SHALL merge pending history through the legacy path in the same SQLite read snapshot. Published live, paused and not-yet-durable jobs SHALL take precedence over stored history with the same id.

#### Scenario: Stats during backfill

- **WHEN** the retained ledger includes both ready and pending ended jobs
- **THEN** Stats preserves wire fields, aggregates, filter choices and Forge attribution irrespective of backfill progress
