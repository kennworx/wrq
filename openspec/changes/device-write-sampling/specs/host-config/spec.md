## ADDED Requirements

### Requirement: Device write sampling configuration

The host config SHALL accept an optional `[disk] device` block-device name and `daily_write_warn` threshold in decimal TB, defaulting to 6. An absent device SHALL disable device-write sampling.

#### Scenario: A host enables measurement

- **WHEN** its disk table names `nvme0n1`
- **THEN** its runner SHALL sample that device's block counter

#### Scenario: A host omits the device

- **WHEN** the disk table has no device
- **THEN** its runner SHALL not sample a block counter
