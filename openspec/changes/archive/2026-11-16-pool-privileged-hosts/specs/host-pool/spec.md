## ADDED Requirements
### Requirement: Privileged host eligibility
A privileged job SHALL require per-service job-file consent and the chosen
host's `allow_privileged` flag. Submission SHALL refuse a job if no pool host
permits privileged services, with an error naming `allow_privileged`.

#### Scenario: Only one host permits privilege
- **WHEN** a privileged job is submitted to a pool with one permitting host
- **THEN** only that host is eligible and service consent is still required
