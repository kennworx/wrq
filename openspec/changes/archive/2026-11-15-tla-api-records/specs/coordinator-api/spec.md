## ADDED Requirements

### Requirement: TLA job records
Jobs and history SHALL accept container and TLA records in the same store. A TLA record SHALL
expose its kind, spec module, selected size and content cache id, with CPU and memory demand
derived from the selected size. Kind filters SHALL use the actual record kind in both lists.
The selected size SHALL survive completion, including when chosen from history; older records
SHALL remain readable with submitted and declaration size fallbacks. Waiting reasons SHALL
identify TLA execution as unavailable while the coordinator leaves that kind queued.

#### Scenario: A TLA job shares the queue
- **WHEN** the fixture store contains a container job and a TLA job
- **THEN** jobs and individual details return successfully with each job's kind and resources
- **AND** kind filters select the corresponding records, including ended TLA history

#### Scenario: History selects the size
- **WHEN** a previous duration selects medium without a submitted override
- **THEN** the job and its ended history retain medium with its CPU and memory demand
