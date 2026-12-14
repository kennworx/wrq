## ADDED Requirements

### Requirement: Remove settled prepared images at teardown

After removing a job's containers and waiting `image_teardown_grace` (default two minutes), the runner SHALL try non-forced removal of its claimed ordinary prepared image IDs off the service loop. It SHALL re-inspect the IDs and honor existing ownership, pin, alias, container-use, claim, and sweep reservation protections. Removal failure SHALL NOT change the job outcome.

#### Scenario: Jobs share an image
- **WHEN** one job's teardown runs while another job holds a claim or uses the image
- **THEN** teardown leaves the image alone
- **AND** the last job's cleanup schedules its own attempt at removal

#### Scenario: A tokenless start arrives after teardown won
- **WHEN** teardown removes an image after readiness but before a tokenless start claims it
- **THEN** the runner records an observable pre-create failure and the job can be resubmitted
