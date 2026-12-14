## ADDED Requirements

### Requirement: Keyed ended-job record reads

The coordinator SHALL read the durable full ended-job record by id for job detail, logs, attempt lookup, model resubmission and retention refresh. Pending summary backfill SHALL NOT block these lookups. Live jobs and unsaved changes SHALL remain authoritative until committed.

#### Scenario: Read an ended job before its summary is backfilled

- **WHEN** a client reads an ended job with a stored payload and no typed summary
- **THEN** the keyed lookup returns the same detail and attempt information as the prior read path
- **AND** the detail decodes with the previous client's binding
