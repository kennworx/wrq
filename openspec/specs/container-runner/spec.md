# container-runner Specification

## Purpose
Execute an admitted container job on a local Docker host, recover its attempt across restarts,
and retain its outcome, output and logs while cleaning the resources it created.

## Requirements

### Requirement: Scratch-backed disposable volumes

The runner SHALL prepare scratch-backed disposable volumes when `storage.scratch_dir` is configured,
usable for this start, and the job's `scratch` preference is enabled. It SHALL create each device
directory under
`<scratch_dir>/<instance-id>/<compose-project>/<attempt-id>/<volume>` before Compose creates
it, and SHALL use that directory as a local bind-backed volume. External and job-declared
persistent volumes SHALL NOT be redirected. Without the host setting, when scratch is unusable at
startup, or with `scratch = false`, volume placement SHALL be unchanged. At startup the runner
SHALL check the configured root and its instance directory for access; if either is unusable it
SHALL report the path and reason and continue without scratch for that start. After containers and
volumes are removed at a normal end,
cancellation or failed start, the runner SHALL release the attempt's scratch directories.
Runner state and retained checkpoints SHALL NOT move to scratch. The client status field remains
a separate follow-up step.

Maintenance SHALL sweep scratch directories within this runner's instance subtree after recovering
saved attempts. It SHALL protect scratch named by a saved attempt that has not ended or has not
completed cleanup, and scratch protected by starts in the current process. It SHALL remove other
attempt directories and empty project directories, without traversing other instance subtrees.

#### Scenario: A configured job starts and ends
- **WHEN** a job creates a disposable target volume on a host with usable scratch configured
- **THEN** the device directory is prepared before Compose creates the volume
- **AND** it is removed after the job ends or is cancelled

#### Scenario: Scratch is unavailable at startup
- **WHEN** the configured scratch root is missing or unusable, or its instance directory is unusable at startup
- **THEN** the runner reports the affected path and continues without scratch for that start
- **AND** jobs use the default volume placement

#### Scenario: Recovery preserves live scratch and removes an orphan
- **WHEN** maintenance runs after a runner restart with a recovered live attempt and an orphan scratch directory
- **THEN** it keeps the live attempt's scratch and removes the orphan
- **AND** it keeps scratch for an ended attempt whose cleanup is not complete

#### Scenario: A start overlaps maintenance
- **WHEN** maintenance sweeps while a start has protected its scratch in the current process
- **THEN** it keeps that scratch even if the attempt is not in the recovered set

#### Scenario: A job opts out
- **WHEN** scratch is not configured or the job sets `scratch = false`
- **THEN** no scratch device override is added

### Requirement: Check bind sources on the resolved Compose config
Before creating volumes or containers, the runner SHALL resolve the merged Compose config
with the saved attempt environment and check every started service's bind sources against
the whole job tree. Tree binds SHALL be refused with the service and normalized resolved
path; external paths and named volumes SHALL be accepted. Resolution, decoding or invalid
source failures SHALL end the attempt as error.

#### Scenario: A socket default outside the job tree
- **WHEN** a service mounts `${SOCKET:-/run/user/1000/podman/podman.sock}:/var/run/docker.sock`
- **THEN** the runner accepts the resolved external socket path and starts the job

#### Scenario: A variable points into the job tree
- **WHEN** the saved environment or project `.env` resolves a started service's bind source into the tree
- **THEN** the attempt ends error naming the service and resolved path before creating resources

#### Scenario: Compose cannot resolve a required source
- **WHEN** a mount uses an unset required variable
- **THEN** the attempt ends error before creating resources, without exposing Compose output
- **AND** missing or nonabsolute resolved bind sources are likewise refused

#### Scenario: wrq's own CI Compose file
- **WHEN** a job uses the unmodified `docker.compose/ci.yml`, service `docker-job` and command `[gate]`
- **THEN** its interpolated socket mount is accepted when it resolves outside the tree

### Requirement: Use the compose file's directory as the project directory
Every Compose invocation SHALL use the first compose file's own directory as its project
directory, as `docker compose -f <file>` does by default. The job file's `compose` path SHALL
remain relative to the job tree root. Declared output paths SHALL remain relative to the
container's working directory.

#### Scenario: Nested Compose file in a CI project
- **WHEN** a job names `docker.compose/ci.yml` with `extends.file: db.yml` and build context `..`
- **THEN** Compose reads `docker.compose/db.yml` and uses the job tree root as the build context
- **AND** it reads the project `.env` from `docker.compose/`

### Requirement: Persistent volume declarations use compose keys
A job's persistent volumes SHALL name Compose volume keys. A refusal SHALL list the accepted
keys and explain that resolved external names are not keys. External names with interpolation
SHALL be resolved by Compose before Docker volume creation.

#### Scenario: An interpolated external volume
- **WHEN** the job declares `target` and Compose names it `demo-target-${DEMO_CI_CHECKOUT:?}`
- **THEN** the runner creates the resolved volume name with persistent source labels
- **AND** declaring that resolved name instead of `target` reports the allowed keys

### Requirement: Execute one admitted container job
The runner SHALL execute an admitted container job as a detached compose project under a short
unique project name (`wrq-<first 8 characters of the job id>`, then `-<n>` for attempt number `n`
from 1 on) with the generated override, without automatic retry. Every started service SHALL have its
assigned cpuset, CPU and memory limits. Declared persistent volumes SHALL be created
before start with source labels and preserved after the job; per-run resources SHALL be labelled.

#### Scenario: Two jobs share the first eight characters of their ids
- **WHEN** a job starts while another job on the Docker host already has its eight-character name (a volume of that name exists)
- **THEN** its project name takes the next longer prefix of its id, so containers, networks, volumes and built images of the two never share a name
- **AND** the full job id stays in the `wrq.job` label, by which a restarted runner finds the resources

#### Scenario: A limited job exits
- **WHEN** the admitted main service exits zero or nonzero
- **THEN** the attempt ends passed or failed with its exit code, after declared outputs are copied
- **AND** labelled containers, networks and per-run volumes are removed, as are recorded built image IDs when no other image or container needs them

#### Scenario: A build is interrupted before recording its images
- **WHEN** a labelled image has no durable record proving that the job built it
- **THEN** the sweep leaves it in place and records its image and job IDs as ambiguous
- **AND** inherited labels alone never authorize image removal

### Requirement: Observe and stop an attempt
The runner SHALL expose Queued, Running, Stopping and Ended states. It SHALL distinguish passed,
failed, oom, timeout, cancelled and error. A timeout SHALL be clamped to the host cap. Timeout and
cancel SHALL send TERM followed by KILL after grace. OOM SHALL not cause an automatic retry.
CPU and memory samples, observed peaks and the time of the last output SHALL be retained.

#### Scenario: Stop survives restart
- **WHEN** the runner restarts after saving a timeout or cancel reason
- **THEN** it observes/stops the existing attempt and preserves that reason over the stop exit code

### Requirement: Enforce the shared memory quota without clean cache
The runner SHALL sum each container's cgroup `memory.stat` `anon`, `shmem`, `kernel` less
`slab_reclaimable`, `file_dirty` and `file_writeback`, and end the job oom when the sum
exceeds its quota, even for one container. `kernel` includes `kernel_stack`, `pagetables`,
`slab_unreclaimable` and other kernel allocations; reclaimable slab and clean active and
inactive file cache are excluded. Dirty and writeback pages must be written before reclaim.
When those fields cannot be read, the runner SHALL use `memory.current` less `inactive_file`
for that container. Recorded usage and peaks SHALL continue to use that latter value.

#### Scenario: Clean cache exceeds the quota
- **WHEN** two containers' current memory exceeds their shared quota only because of clean file cache
- **THEN** the quota watch does not stop the job

#### Scenario: Unreclaimable memory exceeds the quota
- **WHEN** the summed quota readings including dirty or writeback pages exceed the quota
- **THEN** the runner stops the job with an oom outcome
- **AND** the reason reports the quota reading, excluded clean file cache when known, and largest service

#### Scenario: A required memory statistic is unavailable
- **WHEN** a container's `memory.stat` cannot be read or lacks a required field
- **THEN** its quota reading falls back to `memory.current` less `inactive_file`, or current alone if inactive is unavailable

### Requirement: Continue observation after a stats failure
When Docker stats fails, the runner SHALL inspect the sampled containers. If inspection confirms
that a sampled container has stopped, or inspection reports that the sampled container no longer
exists, it SHALL retain prior usage and continue observation.
Otherwise it SHALL return the original stats error with its full Docker diagnostic.

#### Scenario: Stats stream ends during observation
- **WHEN** Docker stats returns EOF while sampling an attempt and inspection confirms a sampled container stopped
- **THEN** the runner retains its previous live and peak usage and continues observation

#### Scenario: A sampled container has stopped
- **WHEN** Docker stats reports a missing container, a stopped container or an inaccessible cgroup path
- **AND** fresh inspection confirms a sampled container is no longer running
- **THEN** the runner retains its previous live and peak usage and continues observation

#### Scenario: Another stats fault occurs
- **WHEN** Docker stats fails and inspection confirms all sampled containers are running, or fails for another reason
- **THEN** observation returns the original Docker error and diagnostic

### Requirement: Recover and sweep safely
Startup SHALL settle persisted attempts from containers and files, idempotently. A host reboot
SHALL end an active container attempt with error: host restarted. Maintenance SHALL sweep only
this host's labelled resources for unknown or ended jobs after the orphan grace period.
Persistent volumes SHALL be excluded from this sweep.

#### Scenario: Repeat recovery
- **WHEN** an ended attempt is observed again
- **THEN** its outcome and end time do not change, and interrupted cleanup can be repeated

### Requirement: Preserve output with retention
Stdout and stderr SHALL remain distinct timestamped records that can be interleaved. CI step
markers SHALL be recognized. Capped logs SHALL retain their head/tail and an omission marker.
Retention SHALL evict only finished attempts, oldest first, on age or disk-floor limits. Records
SHALL retain monotonic sequences and newline termination across restart. Docker continuation
timestamps SHALL be removed; timestamp-shaped job payload SHALL remain unchanged.

#### Scenario: Long output survives recovery
- **WHEN** a log exceeds its cap and the runner restarts
- **THEN** retained head/tail records remain and replay does not duplicate recorded output

#### Scenario: A logical line spans daemon messages
- **WHEN** stdout or stderr emits a line longer than Docker's message chunk size
- **THEN** the retained line contains the original payload without injected daemon timestamps
- **AND** any timestamp text printed by the job and the following lines are preserved

#### Scenario: Final output has no newline
- **WHEN** an ended job's last stdout record has no newline
- **THEN** client replay preserves that absence

### Requirement: Observe host boot and disk space portably
The runner SHALL support Linux and macOS hosts with a local Docker daemon. It SHALL identify
the current boot using Linux's kernel boot id or macOS's kernel boot-session UUID, and preserve the
existing host-restarted outcome. Disk-floor retention SHALL measure available bytes using
POSIX `df -Pk` output. Failed commands or malformed observations SHALL return an error.

#### Scenario: Observe the same boot
- **WHEN** an attempt is recovered without a host reboot on Linux or macOS
- **THEN** its saved boot identity matches the current boot identity

#### Scenario: Calendar-clock correction within a boot
- **WHEN** the calendar clock moves forwards or backwards without a host reboot
- **THEN** the boot identity remains unchanged
- **AND** the runner does not end an active attempt as host restarted because of that correction

#### Scenario: Read disk space on either host
- **WHEN** `df -Pk` succeeds with Linux or macOS output
- **THEN** available space is the last line's fourth column multiplied by 1024 bytes
- **AND** inode columns or spaces in the mount path do not alter that value

### Requirement: Retain independent kernel OOM evidence
The runner SHALL classify an attempt as oom when Docker reports OOMKilled OR independently
retained per-container cgroup v2 memory.events oom_kill evidence is positive.

#### Scenario: Docker misses an OOM event
- **WHEN** Docker's flag is false but a container's positive oom_kill evidence was retained
- **THEN** the attempt ends oom even after its cgroup disappears or the runner restarts

Saved timeout and cancel reasons SHALL retain their existing precedence. Exit 137 alone SHALL
remain failed(137), and outcome exit codes SHALL remain unchanged. The runner SHALL NOT retry the
job automatically.

On Linux the runner SHALL attempt observation before starting created containers and retain
positive evidence in the attempt directory before the runtime deletes the cgroup. Recovery
SHALL reuse retained evidence. Observation SHALL require no additional privilege, mount or
runtime change. It SHALL be best-effort: other platforms, inaccessible or missing cgroups,
missed short-lived cgroups, observation outages and failed or malformed evidence SHALL leave
Docker-only settlement available.

#### Scenario: Exit code is not evidence
- **WHEN** the main service exits 137 without a Docker OOM flag or retained positive counter
- **THEN** the attempt ends failed(137)

#### Scenario: Host cannot expose cgroups
- **WHEN** the runner cannot read the container's cgroup or runs on a non-Linux host
- **THEN** Docker's OOMKilled flag remains the sole OOM evidence

#### Scenario: A saved stop reason wins
- **WHEN** the attempt has a saved timeout or cancel reason and positive OOM evidence
- **THEN** settlement preserves the saved reason

#### Scenario: Evidence publication fails
- **WHEN** writing or syncing a positive snapshot fails, or a staging write is interrupted
- **THEN** observation and recovery ignore incomplete staging files
- **AND** positive evidence is accepted only after the complete file and its publication are synced

### Requirement: Recognize a completed Podman stopped state
The runner SHALL settle a non-running main container reported as `stopped` exactly as `exited`
when valid `StartedAt` and `FinishedAt` timestamps show a nonzero start and a later finish.
Existing outcome and exit-code precedence SHALL remain unchanged. Running containers SHALL
continue observation, and created or unfinished non-running containers SHALL retain the
interrupted-start error rather than pass.

#### Scenario: Podman briefly reports stopped before exited
- **WHEN** inspect reports stopped, Running=false and a completed finish after start
- **THEN** settlement uses the exit code, OOM evidence and timeout as for exited

#### Scenario: The main container has not completed
- **WHEN** the container is running, created, or stopped without valid completed timestamps
- **THEN** it is not classified as passed or failed from its exit code

### Requirement: Decode runtime log timestamps within frame boundaries
The runner SHALL accept valid timestamped multiplexed log frames from Docker, Docker Desktop
and Podman for its non-TTY containers. It SHALL read each RFC3339 timestamp through its space
delimiter within the declared frame length, with a fixed prefix-size bound. It SHALL preserve
stdout/stderr identity, per-stream order, timestamp values, newline termination and job text,
including timestamp-shaped job text at continuation boundaries.

#### Scenario: Podman emits a short timestamped frame
- **WHEN** a frame contains a seconds-resolution timestamp with a numeric UTC offset
- **THEN** the runner retains the original text and stream with the equivalent timestamp
- **AND** a valid frame shorter than Docker's fixed timestamp prefix is accepted

#### Scenario: A container emits no output
- **WHEN** a successful logs response has an empty body
- **THEN** it produces no output records and no log fault

### Requirement: Contain log collection faults within the attempt
The runner SHALL contain failed log collection within its attempt, including invalid or
truncated frame headers, timestamps or payloads, with an error outcome and an explanatory
diagnostic. The runner SHALL save the ended attempt before labelled cleanup, and SHALL NOT
terminate the coordinator from the log fault or leave the attempt Running. Subsequent observation
SHALL preserve that outcome.

#### Scenario: A corrupt log frame is observed
- **WHEN** an active attempt's log response contains a corrupt frame
- **THEN** it ends error with a line describing the log fault
- **AND** subsequent observation returns the same saved outcome without rereading the frame
- **AND** other attempts remain available for observation

### Requirement: Compose receives the attempt's declared environment
Every Compose call for a job, including config resolution, create and start, SHALL receive its
declared environment as process variables, overriding inherited variables and the project `.env`.

#### Scenario: CI fixture uses declared variables
- **WHEN** a job declares the `DEMO_CI_*` variables needed by the `ci.yml` fixture
- **THEN** Compose resolves its build args and external volume names using them
- **AND** the generated override still enforces the admitted resources for the service and sidecars

Other Docker calls and other jobs SHALL NOT receive those variables. `WRQ_JOB_ID` SHALL contain
the attempt id, and the literal token `${WRQ_JOB_ID}` in declared values SHALL be replaced once
by that id; all other declared text SHALL remain literal.

Resolved values SHALL be saved atomically with the attempt before the first Compose call.
Recovery SHALL use those saved values even if the declaration changes; old attempts without
the field SHALL remain readable. Generated CPU and memory limits SHALL remain authoritative.
Compose failure diagnostics SHALL identify the action and environment names without raw command
output or values. Volume-creation errors SHALL likewise omit resolved names that may contain values.
Programs' own stdout/stderr SHALL remain unchanged.

#### Scenario: Recovery and isolation
- **WHEN** the runner recovers an attempt after the job file's env changes
- **THEN** its Compose calls still use the saved values and original job id
- **AND** another job and a non-Compose Docker call do not inherit those values

#### Scenario: Compose prints a secret in a failure
- **WHEN** Compose fails with a diagnostic containing an interpolated declared value
- **THEN** the saved outcome reports the action and variable names without that diagnostic

### Requirement: Saved environments cannot redirect Compose
Before every Compose call, the runner SHALL refuse saved environment names beginning with
`DOCKER_` or equal to `HOME` or `PATH`, without printing values. This SHALL also apply to attempts
saved before job-file validation reserved those variables. No Compose process SHALL start for
such an environment; observation, cancellation and cleanup SHALL keep the runner's daemon.

#### Scenario: Recover an unsafe environment
- **WHEN** a saved attempt contains a Docker control variable in its environment
- **THEN** a Compose call is refused before spawning, identifying the name without its value

### Requirement: Exercise the Compose database example in the gate
The repository SHALL provide an independent runnable example of a built container
job with a real PostgreSQL sidecar. Gate tests SHALL submit it through wrq and
verify health-gated startup, declared output, resource overrides and cleanup.
The privileged variant SHALL require both job and host consent.

#### Scenario: Ordinary database job
- **WHEN** the example is submitted with its declared environment on a Docker host
- **THEN** nested Compose inheritance and build paths resolve, the healthy database is reachable and the job exits zero with its output copied out
- **AND** inspected services have their declared CPU pinning and CPU/memory limits
- **AND** containers, network, per-run volumes and the built image are removed while persistent volumes remain

#### Scenario: Privileged database job
- **WHEN** either required consent is missing
- **THEN** submission refuses the job and identifies the missing consent
- **WHEN** both consents are present
- **THEN** the job runs, status names its privileged service and resource limits remain set
