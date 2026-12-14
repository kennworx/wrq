## ADDED Requirements

### Requirement: Label service builds
The override SHALL label each service build with the job ID and host.

#### Scenario: A service declares a build
- **WHEN** the override is generated for the service
- **THEN** its build carries the job and host labels
