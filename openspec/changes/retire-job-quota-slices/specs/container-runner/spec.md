## ADDED Requirements

### Requirement: Retire ordinary quota slices without repeating Docker cleanup

For an ended attempt outside the placement-lease path, the runner SHALL publish cleanup after successfully removing the attempt's Docker resources, without waiting for quota slice removal. The coordinator SHALL return the grant on that observation. The runner SHALL retain the slice removal obligation across restarts and retry it separately with bounded backoff, without rerunning Docker cleanup. The runner SHALL report the duration of cleanup and of quota removal passes, including the pending step and reason on refusal.

#### Scenario: The helper refuses to remove a slice
- **WHEN** an ordinary attempt's Docker cleanup succeeds but its quota slice remains populated
- **THEN** the coordinator releases the attempt's CPU and memory grant on the cleaned observation
- **AND** the runner retains the quota marker, retries only slice removal and reports what the helper is waiting for

#### Scenario: The runner is switched before the host helper
- **WHEN** the runner encounters a saved quota marker and the installed helper does not support checked retirement
- **THEN** the runner retains the marker and retries the checked retirement request without sending the legacy removal request

#### Scenario: A container is still present
- **WHEN** the helper finds a conmon process in the owned slice whose container still exists or whose absence cannot be established
- **THEN** it does not signal the process or stop the populated slice

#### Scenario: An exec-session monitor outlives its container
- **WHEN** a verified conmon process in the owned slice refers to a container that Podman confirms is absent
- **THEN** the helper may signal that process and stops the slice only after it is empty
