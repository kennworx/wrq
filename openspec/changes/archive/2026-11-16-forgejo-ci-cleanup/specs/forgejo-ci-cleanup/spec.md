## ADDED Requirements

### Requirement: Clean up a stopped Forgejo task

The runner SHALL attach Forgejo task containers to the CI job's labelled network and remove
the task containers when the one-job ends. It SHALL leave task-mounted volumes and report their
names, creation times and mounting containers when the task may remain claimed.

#### Scenario: A one-job is killed

- **WHEN** the one-job stops after creating task containers and volumes
- **THEN** the runner removes its task containers and preserves its mounted volumes and other tasks' resources

#### Scenario: A volume cannot be attributed safely

- **WHEN** a killed one-job left a task-mounted volume
- **THEN** the runner leaves it and reports its name, creation time and mounting task container in the job log

#### Scenario: Cleanup is interrupted

- **WHEN** the runner restarts during task cleanup
- **THEN** it resumes the saved cleanup without reporting the same cleanup twice
