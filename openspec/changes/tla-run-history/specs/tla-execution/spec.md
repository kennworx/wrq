## ADDED Requirements

### Requirement: Keep the history of TLA runs
The coordinator SHALL keep, behind its storage trait, one entry for each run of a TLA or Quint
job, keyed by project, job name and configuration name, in the same store as its queue. An entry
SHALL hold the job id, the engine and its identity, the hash of the model's sources and of its
configuration, the size, host and source, the start and end times, the outcome, whether the run is
complete (the engine finished: passed or unexpected) or partial, the running time, final depth,
generated, distinct and queue counts, peak memory, peak disk and the time spent paused. The
level series SHALL be a separate record linked to the entry, read only on request. The entry SHALL
be written when an attempt settles, ended or paused, and replaced when a paused run settles again,
so a paused-then-resumed run is one entry that counts its pause time. A result answered from the
cache SHALL add no entry. A store created before the history existed SHALL be upgraded on open
without losing its queue or level rows.

#### Scenario: A run settles
- **WHEN** a TLA attempt ends
- **THEN** one entry exists for its key, holding the totals, the hashes and the host, and its level series is stored apart

#### Scenario: A paused run resumes
- **WHEN** a run paused at its cap is resumed and then ends
- **THEN** its key has one entry that began at the first attempt, with the pause time and the whole series

#### Scenario: A cache hit
- **WHEN** a submission is answered from a completed result
- **THEN** no entry is added

#### Scenario: An old store
- **WHEN** a store without the history tables is opened
- **THEN** the tables are added and the queue and level rows are unchanged
