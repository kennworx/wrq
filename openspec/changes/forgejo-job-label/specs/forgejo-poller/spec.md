## ADDED Requirements

### Requirement: Take only jobs that carry the job label

When host config sets a job label, the poll SHALL return only waiting jobs whose `runs-on` labels include it, and SHALL leave every other job to its runner. Without a job label it SHALL return every waiting job.

#### Scenario: Jobs of two runners wait

- **WHEN** the job label is `wrq-ci` and Forgejo reports waiting jobs for `ubuntu-latest`, for no label and for `wrq-ci` with `cpu-4`
- **THEN** the poll returns only the job with `wrq-ci`

#### Scenario: No job label is set

- **WHEN** host config sets no job label
- **THEN** the poll returns all three jobs
