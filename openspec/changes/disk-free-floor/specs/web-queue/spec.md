## ADDED Requirements

### Requirement: Hosts show free disk space

The Hosts page and `GET /api/hosts` SHALL show, for each filesystem a host's runner reported, its free
bytes, size and floor, and the page SHALL say that the host admits no new job while it is under the floor.

#### Scenario: A host is under its floor

- **WHEN** a host reports 12 GiB free against a 59 GiB floor
- **THEN** its card shows `disk 12.0 GiB free` and `below the 59.0 GiB floor: no new jobs`
