## ADDED Requirements

### Requirement: Bounded CPU series in the job list
`GET /api/jobs` SHALL include at most 60 CPU samples for each running job that has samples, using `t` (elapsed seconds) and `cpu` (cores used) points from its current attempt's resource series in chronological order. It SHALL omit the field for other jobs and SHALL NOT include full resource samples in the list.

#### Scenario: A running job has more than 60 samples
- **WHEN** the list includes a running job with more than 60 resource samples
- **THEN** it returns at most 60 CPU points spanning the first available reading through the latest, even after the job detail's recent resource series has rolled over
