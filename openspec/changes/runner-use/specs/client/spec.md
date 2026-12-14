## ADDED Requirements

### Requirement: Ask the runner what it uses

`wrq status --runner` SHALL ask the runner and print one line, `runner uses <n> MiB and <p>% CPU averaged over <h>h <mm>m`, the memory being the runner process's resident memory now and the CPU the time of the process and of the `docker` calls it has waited for, averaged since the service began to count. Where the runner cannot read its use it SHALL say `runner use is not readable on this runner`. It prints no job list.

#### Scenario: A runner that reads its use

- **WHEN** the runner uses 53556 KiB and 6960 s of CPU over 3 h 12 min and `wrq status --runner` is run
- **THEN** it prints `runner uses 52.3 MiB and 60.4% CPU averaged over 3h 12m`
