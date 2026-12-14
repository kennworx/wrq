## ADDED Requirements
### Requirement: Quint jobs carry the data of TLA jobs
A Quint job SHALL record the level series, facts, estimate inputs, pause probe and checkpoint
exactly as a TLA job does, through the same code. The supervisor SHALL record a heartbeat row
every ten seconds while the model is being prepared, a resubmitted Quint job SHALL be pinned
to the host that holds its checkpoint, and its page SHALL read its size from that host's ledger.

#### Scenario: Same output, same records
- **WHEN** a Quint job and a TLA job run the same engine output
- **THEN** their level rows, counters, probe, cap reason and resume markers are the same

#### Scenario: Preparation takes long
- **WHEN** Quint has been preparing a model for ten seconds
- **THEN** a heartbeat row with the running time so far and no counters is recorded

#### Scenario: Resubmission
- **WHEN** a Quint job is submitted again
- **THEN** it is pinned to the host of its earlier run, as a TLA job is

#### Scenario: Page and status
- **WHEN** a Quint job and a TLA job have the same detail
- **THEN** the page's Running row and progress panel show the same states, rate, estimate and pause probe for both, and no page code branches on the kind

#### Scenario: A real model that never ends
- **WHEN** a Quint model that never ends runs on Docker to its cap and resumes
- **THEN** rows appear while it runs, its pause carries a probe, and the resumed attempt continues the series
