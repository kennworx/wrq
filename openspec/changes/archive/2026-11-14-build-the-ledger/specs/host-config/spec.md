## ADDED Requirements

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
