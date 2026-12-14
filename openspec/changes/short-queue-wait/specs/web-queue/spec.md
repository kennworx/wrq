## ADDED Requirements

### Requirement: Compact Queue table
The Queue table SHALL fill the width of its card at narrow and wide widths. The number column SHALL remain narrow while Job and Expected share the remaining width.

#### Scenario: Read why a job is waiting
- **WHEN** the Queue lists a job with a wait reason
- **THEN** Expected shows the elapsed wait and a short cause with its key figure when available, in at most two short lines, without an ellipsis except on a job's hold reason
- **AND** a held job shows `held: <reason>` with the whole reason, cut visually to one line with an ellipsis, and it can still be expanded to read it
- **AND** when the cause is shortened, activating it with a keyboard, touch, or pointer expands the full reason without opening the job
- **AND** a TLA or Quint job's expected length stays visible in its Job column
- **AND** the API and `wrq status` keep the same reasons

#### Scenario: The CPU reservation holder starts between polls
- **WHEN** a host wait names a CPU reservation holder and a newer snapshot from the same coordinator process shows the holder as held or no longer queued
- **THEN** the Queue and Hosts pages SHALL omit that obsolete reason, including its detail
- **AND** an equal, older, or unorderable job snapshot SHALL NOT hide the host's reason

#### Scenario: Name the blocker and its figures
- **WHEN** the wait is for CPUs or memory and the sentence gives the free and needed amounts
- **THEN** Expected shows both, and a memory need with an overrun margin shows both parts, as `70 GiB free, need 41+30`
- **AND** figures drop a trailing `.0`
- **AND** a job with a tmpfs reserve, whose ledger writes memory in MiB, shows the same, sized by the page's size library: `500 MiB free, need 1.1 GiB`, never `1024 MiB`
- **AND** a tmpfs memory cap blocker (`memory 1100 MiB (1000 MiB + 100 MiB tmpfs) above the pool cap 1024 MiB (job 3f9a1c2b)`) is named in its own words, not read as the memory figures
- **WHEN** another blocker holds the job
- **THEN** Expected names it, an unrecognized one in its own words without the queue position, and never shows a generic text
- **AND** CPU and memory figures that the sentence prints beside it are not shown as the cause
- **WHEN** the job waits for disk space
- **THEN** Expected shows the free space of the host's disk report, never the free memory
- **WHEN** a memory hold or a tests or lent pool sentence is the cause
- **THEN** Expected shows its free amount, or the pool's obstacle when it names one (brake, ramp, load, capacity or declared need, settling, start confirmation, a frozen job, saturation or counted demand), never the free room beside it
- **AND** a pool barred to the job is not the one shown, and of two pools reporting equal room the tests pool is
- **WHEN** the record names no blocker
- **THEN** Expected shows only the elapsed wait
