## ADDED Requirements

### Requirement: A free-space floor

A host config SHALL accept a `[disk]` table with `min_free` (a size such as `50GiB`, above zero) and
`min_free_percent` (0 to 100). The floor of a filesystem SHALL be the larger of `min_free` and
`min_free_percent` of the filesystem's size. A table or key left out SHALL take the default: 50 GiB
and 10 percent.

#### Scenario: The larger value is the floor

- **WHEN** a config has the defaults
- **THEN** the floor of a 100 GiB filesystem is 50 GiB and that of a 1 TiB filesystem is 10 percent of it

#### Scenario: A bad value is refused

- **WHEN** a config sets `min_free = "0GiB"` or `min_free_percent = 101`
- **THEN** it is refused with an error naming the key
