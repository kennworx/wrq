## ADDED Requirements

### Requirement: Raw job declarations remain private
Public job records returned by coordinator verbs SHALL replace the raw `job_file` with an empty
string. Internal durable records SHALL retain the original declaration for execution and recovery.
Job and Submission debug output, including containing Request, Response and State records, SHALL
omit raw declarations and their environment values.

#### Scenario: Status and list with a secret environment
- **WHEN** a submitted job file contains a secret in an env table
- **THEN** status/list JSON and debug output do not include that value or the raw declaration
- **AND** reopening durable coordinator state preserves the full declaration and value
