## ADDED Requirements

### Requirement: A job keeps only its newest complete checkpoint
A resumed model check SHALL keep, of all its attempts' checkpoints, only the newest complete one: when a
resumed attempt ends with a complete checkpoint of its own the earlier ones are removed at the next
maintenance pass, and an attempt that ends without a complete checkpoint SHALL NOT cause the removal of the
last complete one. `wrq status --json` SHALL show the bytes the kept checkpoint holds as `checkpoint_bytes`.

#### Scenario: Three attempts
- **WHEN** a job pauses at a checkpoint, is resumed and pauses again, twice
- **THEN** one checkpoint remains, the newest, and `checkpoint_bytes` is its size

#### Scenario: An incomplete newest attempt
- **WHEN** a resumed attempt ends without a complete checkpoint
- **THEN** the job is paused on the previous complete one, which stays

#### Scenario: A job ends
- **WHEN** a resumed job passes
- **THEN** no checkpoint remains and `checkpoint_bytes` is absent
