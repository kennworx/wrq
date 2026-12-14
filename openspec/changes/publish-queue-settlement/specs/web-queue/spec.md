## ADDED Requirements

### Requirement: Queue snapshot age on the page
The page SHALL show the queue snapshot's age alongside the job list when reported by the coordinator.

#### Scenario: A stale list still answers
- **WHEN** a jobs poll succeeds with an old queue snapshot
- **THEN** the age shown SHALL be that of the returned snapshot, not the age of the page's fetch

#### Scenario: A refresh fails but cached jobs remain visible
- **WHEN** a jobs poll fails and the page still shows rows from its last successful poll
- **THEN** the page SHALL keep the age of those rows visible alongside the error when the coordinator supplied it
