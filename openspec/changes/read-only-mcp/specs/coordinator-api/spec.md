## ADDED Requirements

### Requirement: A host's state and usable memory

Each host in `GET /api/hosts` SHALL carry its `state` (`up`, `silent` or `down`; `up` for a
single-host coordinator) and `usable_memory_mib`, the memory its ledger allows jobs to hold, beside
`free_memory_mib`. The fields are additive.

#### Scenario: A silent host
- **WHEN** a pool host has not answered for its silent time
- **THEN** its entry in the hosts list has `state` `silent`
- **AND** a host that answers has `state` `up`
