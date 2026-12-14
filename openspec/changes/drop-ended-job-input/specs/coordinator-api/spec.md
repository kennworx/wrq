## ADDED Requirements

### Requirement: An input lives only while its job has not ended
The coordinator SHALL keep a job's input tree and archive only while the job has not ended, and SHALL
remove them when the job ends and in every retention pass. A paused job SHALL keep its input until it is
cancelled. Jobs with identical input SHALL share one tree, kept until the last of them has ended. The job
page, `wrq status`, the history and the logs of an ended job SHALL NOT read its input.

#### Scenario: A job ends
- **WHEN** a job passes, fails, errors, times out, is cancelled or is lost with its host
- **THEN** its tree and archive file are removed, though its attempt record and log remain

#### Scenario: A paused job
- **WHEN** a job pauses and later is cancelled
- **THEN** its input is kept while it is paused and removed when the cancel ends it

#### Scenario: Replace a paused check after a resume fails
- **WHEN** the coordinator accepts a fresh attempt from the paused check's saved inputs
- **THEN** it retires the paused check after the fresh attempt has taken the input reference; the input is not retained on behalf of the retired check

#### Scenario: Two jobs share one input
- **WHEN** one of two jobs with identical input ends
- **THEN** the tree stays until the other job has ended too
