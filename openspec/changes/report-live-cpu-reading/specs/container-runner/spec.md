## ADDED Requirements

### Requirement: Time of the live CPU reading
The runner SHALL timestamp a job's live CPU rate when measured. The coordinator SHALL advance the job meter and live CPU series only on a newer reading, not on a poll that repeats an old reading.

#### Scenario: A Forgejo task is running
- **WHEN** samples of a running Forgejo job include CPU measurements of its task containers
- **THEN** those measurements refresh the job's CPU reading and advance its meter

#### Scenario: CPU sampling fails
- **WHEN** the coordinator receives another observation of a job without a newer CPU rate
- **THEN** the time of the last CPU reading is unchanged
