## ADDED Requirements

### Requirement: Poll at the configured interval

When the host config has a `forgejo` table, the coordinator SHALL poll the waiting jobs of its repositories at the configured interval without blocking the queue. An API error SHALL NOT stop polling, and SHALL be reported once per change in its text, not once per poll, with a line when polling recovers.

#### Scenario: The API fails repeatedly

- **WHEN** every poll for a minute fails with the same HTTP status
- **THEN** one problem line is reported, polling continues, and one recovery line follows the first success

### Requirement: Queue each new handle as a CI container job

For each waiting handle not yet recorded, the coordinator SHALL queue a container job that runs the one-job request, through the ledger, or the pool in pool mode, with the CI priority, so that the normal CPU, memory and priority rules apply. A handle that cannot be queued SHALL NOT be recorded and SHALL NOT hold up the others.

#### Scenario: Two handles and a busy host

- **WHEN** two handles wait while a test job holds every CPU a CI job needs and another test job waits
- **THEN** both CI jobs are queued ahead of the waiting test job, and the first runs, pinned and limited to the profile's CPUs and memory, when the holder ends

#### Scenario: A job that can never fit

- **WHEN** the host cannot give a CI job its CPUs
- **THEN** the ledger's refusal is reported and no handle is recorded

### Requirement: Deduplicate handles durably

A handle SHALL be recorded in the same committed state as its job. A handle polled again, or seen after a restart, SHALL start no new job. A handle not seen waiting for ten minutes SHALL be forgotten; if it is seen again its job SHALL NOT run again.

#### Scenario: A restart

- **WHEN** the coordinator restarts while Forgejo still lists the same waiting handles
- **THEN** no job is queued or started for them

### Requirement: Write the runner config when the CPUs are pinned

Where the job is started, the coordinator SHALL write a CI job's runner config, with the pinned CPU ids and the memory limit as container options, readable by its owner only, before the job's container is created, and SHALL copy the config and the registration into the container before it starts. A config file that already exists SHALL be narrowed to mode 600, not trusted.

#### Scenario: A job is admitted on CPUs 2 and 3

- **WHEN** admission pins a CI job to CPUs 2 and 3
- **THEN** its config file holds `--cpuset-cpus 2,3` and the memory limit, with mode 600, and the container holds the same content at `/data/config.yaml`

#### Scenario: A config left with wider permissions

- **WHEN** the config file exists with mode 644
- **THEN** it is mode 600 after the job is prepared

### Requirement: Check the registration before starting

Before a CI job is started, the coordinator SHALL check that the registration file is a regular file with mode 600, without reading it, and SHALL refuse to start the job, without repeating any file content, if it is not.

#### Scenario: A world-readable registration

- **WHEN** the registration file has mode 644
- **THEN** the job ends in error naming the mode requirement, and no config is written

### Requirement: Give the runner the Docker daemon

A CI job SHALL mount the Docker socket named by `docker_socket` and set `DOCKER_HOST` to it, so the runner can create the workflow's containers. It SHALL run as the container's root (`0:0`), overriding the runner image's user 1000, which can neither read the private files copied into the container nor use a root-owned socket.

#### Scenario: The one-job starts

- **WHEN** a CI job's container runs from an image whose default user is 1000
- **THEN** it runs as `0:0`, reads the config and the registration, and reaches the Docker daemon through the socket

### Requirement: Run a pool's CI jobs on the host that has the CI settings

In a pool, the CI settings SHALL be those of the first host whose config has a `forgejo` table, and every CI job SHALL be pinned to that host and its platform, so its image, paths, socket and cap are the host's own. No other host SHALL be asked to run it.

#### Scenario: Two hosts with different CI settings

- **WHEN** both hosts of one platform have a `forgejo` table and the first is busy while the second is idle
- **THEN** the CI job waits for the first host
