## ADDED Requirements

### Requirement: History limits have defaults

A host config's `history` table SHALL accept `keep_runs`, the number of newest runs of each TLA
configuration to keep, and `max_disk`, the most disk the stored run entries and level series may
use together (written as a whole number of `MiB` or `GiB`). `keep_runs` SHALL default to 50 and
`max_disk` to 1 GiB, each field left out SHALL keep its default, and a zero limit SHALL be
refused with an error naming the key. A config or snapshot written before the table existed SHALL
still read.

#### Scenario: No history table

- **WHEN** a config has no `history` table
- **THEN** it keeps 50 runs per key and at most 1 GiB

#### Scenario: A partial override

- **WHEN** the `history` table sets only `keep_runs = 5`
- **THEN** it keeps 5 runs per key and at most 1 GiB

#### Scenario: A zero limit is refused

- **WHEN** the `history` table sets `keep_runs = 0`
- **THEN** the config is refused with an error naming `history.keep_runs`
