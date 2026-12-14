## ADDED Requirements

### Requirement: A capped job says so in words

A container job the host's memory cap lowered SHALL be shown as "declared 22 GiB, capped to 8 GiB" in `wrq status`, on the job page and on the Running page. A capped job that ends out of memory SHALL have a reason that names the declared memory and the cap: "killed at its memory limit; capped from 22 GiB by the host's container cap of 8 GiB".

#### Scenario: Status of a capped job

- **WHEN** a job declared 22 GiB and the host's cap is 8 GiB
- **THEN** `wrq status` ends its line with `declared 22 GiB, capped to 8 GiB`

#### Scenario: A capped job killed for memory

- **WHEN** a capped job ends out of memory
- **THEN** `wrq run` reports the reason naming 22 GiB and the cap of 8 GiB
