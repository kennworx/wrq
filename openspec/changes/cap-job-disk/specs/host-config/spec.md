## ADDED Requirements

### Requirement: A disk cap per size

A `[sizes.<name>]` table SHALL accept `disk_cap` (a size such as `60GiB`, above zero): the most disk a
model check of that size may use for its scratch, recovery and emitted data together. A size without
the key SHALL have no disk cap. A job SHALL keep the cap of the size it was admitted with, whatever a
reload makes of the config afterwards.

#### Scenario: A cap is read

- **WHEN** a config sets `disk_cap = "20GiB"` for small and nothing for medium
- **THEN** small has a cap of 20 GiB and medium has none

#### Scenario: A bad value is refused

- **WHEN** a config sets `disk_cap = "0GiB"` or `disk_cap = "lots"`
- **THEN** it is refused with an error naming the key
