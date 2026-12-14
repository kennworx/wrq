## ADDED Requirements

### Requirement: The ledger's ended container jobs are bounded
The coordinator SHALL keep at most the 500 most recently ended container jobs in its ledger, dropping the older at
the next save and at a start. It SHALL NOT drop an ended TLA or Quint job, a running job or a paused one. The job
list SHALL NOT open an ended job's attempt file: it SHALL show the count of log lines taken when the job ended.

#### Scenario: More than 500 container jobs have ended
- **WHEN** a container job ends and the ledger then holds more than 500 ended container jobs
- **THEN** the oldest by end time are gone from the ledger at the save that records the ending

#### Scenario: What reads the ledger sees only the kept jobs
- **WHEN** more than 500 container jobs have ended and the oldest were dropped
- **THEN** the job list, `wrq ls --all`, the History list and the Stats page (every window, `all` included, with its totals of waste, usage and per-name rows) cover the newest 500 ended container jobs and every model check, and the dropped jobs do not count in them; the run history of model checks in the store (`record_run`) is unaffected and keeps the older runs under its own retention

#### Scenario: An ended model check
- **WHEN** the ledger holds more than 500 ended jobs and some are TLA or Quint jobs
- **THEN** every ended TLA and Quint job stays

#### Scenario: The job list of an ended job
- **WHEN** the job list shows an ended job whose lines were counted
- **THEN** it reports that count without reading the job's attempt file, and the job's own page still counts the file
