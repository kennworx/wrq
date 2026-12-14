## MODIFIED Requirements

### Requirement: Recover and sweep safely
Startup SHALL settle persisted attempts from containers and files, idempotently. A host reboot
SHALL end an active container attempt with error: host restarted. Maintenance SHALL sweep only
this host's labelled resources for unknown or ended jobs, once the orphan grace period (10 minutes
by default) has passed since the later of the resource's creation and its job's end. It SHALL never
sweep a resource of a running or frozen job. Persistent volumes SHALL be excluded from this sweep.

#### Scenario: Repeat recovery
- **WHEN** an ended attempt is observed again
- **THEN** its outcome and end time do not change, and interrupted cleanup can be repeated

#### Scenario: A job that ended a moment ago
- **WHEN** maintenance finds a resource of a job that ended less than 10 minutes ago, though the resource was made earlier
- **THEN** the resource is left in place, and the first maintenance 10 minutes after the end removes it

#### Scenario: A job the runner does not know
- **WHEN** maintenance finds a resource of a job that has no attempt on this runner and is not live or accepted
- **THEN** the resource is removed once it is 10 minutes old, and never earlier

#### Scenario: A running or frozen job
- **WHEN** maintenance finds a resource, however old, of a job that is running or frozen
- **THEN** the resource is left in place
