## ADDED Requirements

### Requirement: Scratch-backed disposable volumes

The runner SHALL prepare scratch-backed disposable volumes when `storage.scratch_dir` is configured
and the job's `scratch` preference is enabled. It SHALL create each device directory under
`<scratch_dir>/<instance-id>/<compose-project>/<attempt-id>/<volume>` before Compose creates
it, and SHALL use that directory as a local bind-backed volume. External and job-declared
persistent volumes SHALL NOT be redirected. Without the host setting or with `scratch = false`,
volume placement SHALL be unchanged. After containers and volumes are removed at a normal end,
cancellation or failed start, the runner SHALL release the attempt's scratch directories.
Runner state and retained checkpoints SHALL NOT move to scratch. Orphan sweeping and the client
status field remain separate follow-up steps.

#### Scenario: A configured job starts and ends
- **WHEN** a job creates a disposable target volume on a host with scratch configured
- **THEN** the device directory is prepared before Compose creates the volume
- **AND** it is removed after the job ends or is cancelled

#### Scenario: A job opts out
- **WHEN** scratch is not configured or the job sets `scratch = false`
- **THEN** no scratch device override is added
