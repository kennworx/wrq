## ADDED Requirements
### Requirement: Latest job of a stats name
Each row of `names` in `GET /api/stats` SHALL carry `latest_job`, the id of the job of that kind and name that ended last within the answer's window and filters. The coordinator SHALL serve `/stats` as a page like `/ended`.

#### Scenario: Latest job
- **WHEN** three jobs of one name ended four, six and eight minutes ago
- **THEN** the row's `latest_job` is the one that ended four minutes ago
