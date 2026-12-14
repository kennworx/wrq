# forgejo-ci-job Specification

## Purpose
Build the one-job container job request for a waiting Forgejo CI job.
## Requirements
### Requirement: Build the one-job request

For a waiting CI job's handle, repository and profile (CPUs and memory), the coordinator SHALL build a container job request that runs `forgejo-runner one-job --handle <handle>` with a config path in the host's runner image.

#### Scenario: Request contents

- **WHEN** a request is built for a waiting CI job
- **THEN** it carries the profile's CPUs and memory, the CI priority from host config, and a timeout of the host's CI cap plus its grace period
- **AND** it names the generated config and the shared registration as local files to be copied into the container before it starts
- **AND** it mounts only the Docker daemon's socket from the host and names it with `DOCKER_HOST` so the runner can create the workflow's containers
- **AND** its generated `container.network` names this job's labelled default network, for the runner's task and service containers
- **AND** it does not bind-mount its job tree, which holds only its compose file

#### Scenario: A job with the default profile

- **WHEN** a request is built for a handle with the default profile
- **THEN** it asks for 4 CPUs and 8 GiB and runs the one-job command for that handle

#### Scenario: The timeout includes the grace

- **WHEN** the CI cap is 30 minutes and the grace is one minute
- **THEN** the request's timeout is 31 minutes and the runner's `runner.timeout` is 30 minutes

#### Scenario: A handle that is not a single token

- **WHEN** the handle is empty, starts with `-` or contains whitespace
- **THEN** the request is refused without repeating the handle

### Requirement: CI outranks tests and TLA

The CI priority SHALL default above the default priority of container and TLA jobs, so a waiting CI job is admitted before a waiting test job when CPUs free up.

#### Scenario: A CI job and a test job wait

- **WHEN** a test job and then a CI job wait for the same general CPUs
- **THEN** the CI job is admitted first

### Requirement: Keep secrets out of the request

The request SHALL name the registration file by path only. No secret value SHALL appear in the request, its Debug output, its generated config or any error.

#### Scenario: A registration file holds a secret

- **WHEN** a request is built for a registration file that contains a secret value
- **THEN** the request, its Debug output and its config do not contain that value

### Requirement: Distinguish a confirmed claim refusal

After cleanup, wrq SHALL cancel a CI Job whose exact-handle request verifiably completed without a task. It SHALL release the reservation, not warn that the task may remain claimed, and not read or publish a task conclusion for that Job. A missing task id or one-job exit code alone SHALL NOT prove a refusal.

#### Scenario: Another site already claimed the handle

- **WHEN** the one-job exits with complete refusal evidence and no evidence of a task of its own
- **THEN** wrq cleans up and settles the Job as cancelled, with no task conclusion lookup

#### Scenario: The fetch fails without a task id

- **WHEN** the one-job fails or the refusal evidence is missing or incomplete and there is no task id
- **THEN** wrq reports an error after cleanup
