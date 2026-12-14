## ADDED Requirements

### Requirement: Moving a job's containers to another cpuset

The runner SHALL move every running or created container of an attempt to a given cpuset with `docker update --cpuset-cpus`, leaving their CPU quotas as they are. A container that is exited, gone or removing SHALL not be updated, and one whose update failed but that is exited or gone afterwards SHALL count as moved. Every container SHALL be tried before a failure is reported.

#### Scenario: Job containers
- **GIVEN** an attempt with two containers, and another job's container
- **WHEN** the runner is asked to move the attempt
- **THEN** the attempt's containers have the new cpuset and the other job's container is unchanged

#### Scenario: One container cannot be updated
- **GIVEN** the update of one running container fails
- **WHEN** the runner moves the attempt
- **THEN** the other containers are still moved and the failure names the container
