## ADDED Requirements

### Requirement: Contact times of a lost host

A host config SHALL accept a `[contact]` table with `silent_after`, `down_after` and `lost_grace`,
written as durations. They SHALL default to 30 seconds, 2 minutes and 10 minutes, a table SHALL
override only the fields it names, and a time of zero SHALL be refused with an error naming its key.

#### Scenario: Defaults

- **WHEN** a config has no `contact` table
- **THEN** a host is marked silent after 30 seconds, down 2 minutes later, and a lost-contact job is kept 10 minutes

#### Scenario: A zero time is refused

- **WHEN** `contact.silent_after` is `0s`
- **THEN** the config is refused with an error naming `contact.silent_after`
