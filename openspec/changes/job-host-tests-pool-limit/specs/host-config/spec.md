## ADDED Requirements

### Requirement: job-host example uses a limit-mode tests pool

The job-host example host config SHALL configure the tests pool over general CPU ids 16–31 in `limit` mode. The per-container quota remains in force for sidecars, whose use will be included by later admission by measured demand; current admission counts a job's declaration once.

#### Scenario: Load the job-host example

- **WHEN** the job-host example host config is loaded
- **THEN** its tests pool uses ids 16–31 in `limit` mode
