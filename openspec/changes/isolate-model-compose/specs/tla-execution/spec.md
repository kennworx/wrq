## ADDED Requirements

### Requirement: Isolate generated model Compose files
The runner SHALL write each TLA or Quint attempt's generated Compose file in that attempt's directory, not in the shared job tree. It SHALL record the path in the attempt and use it for all Compose calls, including any after a restart.

#### Scenario: Concurrent starts share a job tree
- **WHEN** several model checks from one job tree start concurrently
- **THEN** each attempt uses its own generated Compose file and the job tree remains unchanged

#### Scenario: The runner reopens an attempt
- **WHEN** the runner reloads an existing attempt
- **THEN** the attempt still identifies the same generated Compose file
