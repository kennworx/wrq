# host-config Specification

## Purpose
The host config defines a host's home CPUs, memory and reserve, and the sizes with their CPUs,
memory, time cap and `may_borrow`, so the ledger knows which resources jobs may use.

## Requirements

### Requirement: Optional scratch storage path

The host config MAY set `[storage] scratch_dir` to an absolute path; it SHALL default to absent,
and a relative path SHALL be refused. The config response SHALL retain this setting. The setting
alone SHALL NOT redirect volumes or move runner state and checkpoints.

#### Scenario: Configured path

- **WHEN** `storage.scratch_dir` is `/srv/ci/scratch`
- **THEN** the parsed host config and config response retain that path

#### Scenario: Missing or relative path

- **WHEN** `scratch_dir` is omitted or is relative
- **THEN** it is absent when omitted and the relative path is refused

### Requirement: CPU lists are explicit

A host config SHALL list the TLA-affined CPU ids and the general CPU ids. A CPU id left out of both
lists is the reserve and no job is pinned to it. A CPU id SHALL NOT appear twice, in one list or in
both.

#### Scenario: Both lists are read

- **WHEN** a config lists TLA ids 16 to 31 and general ids 0 to 11
- **THEN** the TLA side's home is those 16 ids and the general side's home those 12, and the ids 12 to 15 are in neither

#### Scenario: An id listed twice is refused

- **WHEN** a config lists CPU 16 in both lists
- **THEN** it is refused with an error naming CPU 16

### Requirement: Memory has a reserve

A host config SHALL give the host's memory and a reserve smaller than it. Usable memory is the host's
memory minus the reserve. Memory is written as a whole number of `MiB` or `GiB`.

#### Scenario: A reserve that leaves nothing is refused

- **WHEN** the reserve equals or exceeds the host's memory
- **THEN** the config is refused with an error giving both numbers

#### Scenario: A malformed value names its key

- **WHEN** `memory.total` is `125`
- **THEN** the config is refused with an error naming `memory.total`

### Requirement: Sizes have defaults and may be overridden

A host config SHALL give small, medium and big the defaults 4, 8 and 16 CPUs; 20, 45 and 90 GiB; time
caps of 5 minutes, 30 minutes and 3 hours; and `may_borrow` true, true and false. A `[sizes.<name>]`
table SHALL override only the fields it names. A size of zero CPUs or zero memory SHALL be refused.

#### Scenario: Defaults

- **WHEN** a config has no `sizes` table
- **THEN** the sizes are the defaults above

#### Scenario: A partial override

- **WHEN** `[sizes.big]` sets only `cpus = 12`
- **THEN** big has 12 CPUs and its default memory, time cap and `may_borrow`

### Requirement: Container lending is opt-in and capped

The `[container]` table SHALL accept `may_borrow_tla`, default false, and
`borrow_tla_max_cpus`, default zero. The cap SHALL NOT exceed the number of TLA CPUs. A zero cap
lends no CPUs even when lending is enabled. Snapshots without these fields SHALL use the defaults.

#### Scenario: An excessive lending cap is refused

- **WHEN** `borrow_tla_max_cpus` exceeds the count of TLA CPUs
- **THEN** the config is refused naming `container.borrow_tla_max_cpus`

### Requirement: Forgejo CI settings have defaults

A host config's `forgejo` table SHALL accept a CI priority, a CI cap, a grace period, the runner image, the registration file path and the config directory, and SHALL default each. The default priority SHALL be above the container and TLA defaults. A zero CI cap SHALL be refused. A config written before these fields existed SHALL still read.

#### Scenario: Only the required fields are given

- **WHEN** the `forgejo` table names repositories and a token file
- **THEN** the priority exceeds the container and TLA defaults and the cap and grace take their defaults

#### Scenario: A zero cap is refused

- **WHEN** the `forgejo` table sets `ci_cap = "0s"`
- **THEN** the config is refused
