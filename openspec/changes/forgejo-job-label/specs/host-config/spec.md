## ADDED Requirements

### Requirement: Forgejo jobs may be limited to a job label

A host config's `forgejo` table SHALL accept `job_label`, a label a job's `runs-on` must carry for wrq to take the job, and SHALL default to none. A config or snapshot written before the key existed SHALL still read.

#### Scenario: No label by default

- **WHEN** the `forgejo` table names repositories and a token file only
- **THEN** `job_label` is none

#### Scenario: A label is given

- **WHEN** the `forgejo` table sets `job_label = "wrq-ci"`
- **THEN** the configured job label is `wrq-ci`
