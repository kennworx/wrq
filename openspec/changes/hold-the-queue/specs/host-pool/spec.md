## ADDED Requirements

### Requirement: A held queue places nothing on any host

A pool with a hold of the whole queue SHALL place no job on any host, however many hosts answer, and
a host that joins or comes back SHALL not open it. The hold SHALL be part of the stored pool and
SHALL survive a restart of the coordinator and a reading of the pool config again.

#### Scenario: A held pool
- **WHEN** the queue of a pool is held and the coordinator restarts
- **THEN** a queued job is still not placed, and after the release it is placed
