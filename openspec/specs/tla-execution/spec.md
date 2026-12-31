# tla-execution Specification

## Purpose
Run admitted TLA jobs with pinned checking engines, record durable supervisor facts and settle
their results against the configuration's expectation through the shared container lifecycle.

## Requirements

### Requirement: Expand admitted TLA jobs
The runner SHALL use the admission's CPUs and memory as container limits and checker arguments, running `wrq exec` in an image with pinned engine identities.

#### Scenario: Host size admission
- **WHEN** a TLA job is admitted
- **THEN** its container is pinned to the ledger's CPU ids and memory limit and the engine uses that CPU count and matching memory limit

#### Scenario: Explicit timeout override
- **WHEN** a configuration or job declares a timeout
- **THEN** that timeout replaces the size's default time cap, including a longer timeout

### Requirement: Model-check scratch on configured hosts
When `[storage] scratch_dir` is usable at startup, a TLA or Quint attempt SHALL mount its engine
scratch at `/job/state/scratch` using the instance-scoped disposable `scratch` volume. The directory
is prepared before the container starts and released with the attempt; maintenance removes orphaned
attempt directories. Retained snapshots and `state/recover` remain on the system disk, and the
supervisor's disk reading continues to count scratch. Without the setting, or when scratch is unusable
at startup, every model check's scratch remains in the container layer for that start.

#### Scenario: A configured attempt starts and ends
- **WHEN** a TLA or Quint attempt using tlx starts on a host with usable scratch configured
- **THEN** its engine scratch is mounted from `<scratch_dir>/<instance-id>/<project>/<run>/scratch`
- **AND** the directory is removed on completion or cancellation

#### Scenario: TLC on a configured host
- **WHEN** a TLA or Quint attempt using TLC starts on a host with scratch configured
- **THEN** its engine scratch is mounted from `<scratch_dir>/<instance-id>/<project>/<run>/scratch`
- **AND** published checkpoint generations remain off the scratch pool

#### Scenario: Configured scratch is unavailable
- **WHEN** the configured scratch root or its instance directory is unusable at startup
- **THEN** the runner reports the affected path and starts without scratch for that start
- **AND** model-check scratch remains in the container layer

#### Scenario: A host has no scratch setting
- **WHEN** a model check starts without `storage.scratch_dir`
- **THEN** no scratch volume is added to its container

### Requirement: Supervise and settle TLA engines
The supervisor SHALL enforce the running time cap and atomically record exit status, counters, checkpoint and memory facts in a generic envelope with a TLA payload. The runner SHALL settle those facts idempotently against the expected result.

#### Scenario: Expected results
- **WHEN** a model passes a must-pass configuration or fails the named property of a must-fail configuration
- **THEN** the outcome is passed

#### Scenario: Unexpected result
- **WHEN** the checker completes with a different result than expected
- **THEN** the outcome is unexpected result

#### Scenario: Container memory kill
- **WHEN** the container runtime or retained kernel evidence reports a memory kill
- **THEN** the outcome is oom even when supervisor facts are absent

#### Scenario: Supervisor exits before recording facts
- **WHEN** the state copy completes and a TLA or Quint supervisor exits nonzero without a facts file, or reports a preparation failure without one
- **THEN** the outcome is failed with its exit status and the record's note includes its last log line and the first `Error [` line when present; a preparation failure names its cause
- **AND** memory kill and cancellation retain their own outcomes

#### Scenario: State copy fails before settlement
- **WHEN** a nonzero supervisor exit is followed by an incomplete state copy with no facts file
- **THEN** the outcome is error rather than attributing the missing facts to the supervisor

#### Scenario: Successful supervisor leaves no facts
- **WHEN** the supervisor exits zero without a preparation failure and its facts file is missing
- **THEN** the outcome is error with a cannot-read-supervisor-facts note

### Requirement: Cancelled model checks do not copy state
When a cancellation stops a TLA or Quint attempt, the runner SHALL NOT copy its
`/job/state` directory before settling it. A check that already ended before the
cancel is observed retains its original outcome and normal settlement.

#### Scenario: Cancel a running model check
- **WHEN** cancellation stops its containers
- **THEN** the attempt ends cancelled without copying its state directory

### Requirement: State copying by attempt ending
The runner SHALL copy a TLA or Quint attempt's `/job/state` for a requested pause, a cap stop,
or a system pause so it can retain a checkpoint. Normal settlement also copies state for an OOM
that may retain a checkpoint and for a failed resume when its main container is available; a
failed resume may instead retain an earlier checkpoint. The copy uses the size cap and deadline
below. The attempt remains nonterminal and holds its CPUs and memory in the ledger while the copy
runs; a resume SHALL NOT start until the checkpoint is kept and the job is paused.

A cancelled model check SHALL skip that state copy as specified above. A completed check, a failed
or lost model-check attempt, or one interrupted by a runner stop or host restart currently follows
normal output settlement and copies selected files from `/job/state` when its main container is available. Whether
failed and lost attempts can skip the copy without breaking checkpoint recovery remains an owner
decision ([follow-up #527](https://github.com/martynovs/wrq/issues/527); [recovery finding](https://github.com/martynovs/wrq/issues/508#issuecomment-90698)).
A container job, including one that times out, copies only its declared outputs; it has no model
checkpoint to copy implicitly.

Releasing a paused job's CPUs and memory before its state copy is **not needed**:
206 state copies on the job host over 72 hours took a median of 0.9 s and a maximum of 39 s.
Releasing them earlier would require a durable stopped state, a coordinator ledger release
committed and acknowledged to the local or remote runner before copying, restart replay, and
retention protection while settlement is in progress ([follow-up #527](https://github.com/martynovs/wrq/issues/527); [design](https://github.com/martynovs/wrq/issues/508#issuecomment-91083)).
The 600 s limit is only the copy deadline, not a measured duration; final checkpoint publication
and cleanup are separate settlement work.

#### Scenario: Pause with a checkpoint copy in progress
- **WHEN** a model check's stopped containers have a state copy in progress
- **THEN** its ledger reservation is held and the job is not yet resumable
- **AND** the state copy is subject to the size cap and deadline below

#### Scenario: Container job times out
- **WHEN** a container job times out
- **THEN** the runner copies only its declared outputs and no implicit model-check state

### Requirement: Select retained state before transfer
The runner SHALL copy known state files and selected checkpoints without streaming discarded
scratch. Snapshot pointers and supervisor facts select retained generations; when both records
are absent, bounded container change metadata identifies a legacy checkpoint. If none can be
identified, the attempt records `no recoverable state`, never falls back to a full scratch copy,
and retains its normal outcome handling. Committed series and other selected small files are
published even without a checkpoint. Selected transfers share the state-copy deadline and size cap.

#### Scenario: No checkpoint after interruption
- **WHEN** a model check ends before its first checkpoint with committed series samples
- **THEN** settlement retains those samples and reports `no recoverable state`

#### Scenario: Unselected scratch stalls
- **WHEN** a stopped model check has a selected checkpoint and a large or stalled scratch tree
- **THEN** settlement transfers the selected checkpoint without streaming discarded scratch

### Requirement: Bound the state copy deadline
The runner SHALL give a state-directory copy at most 600 seconds. At the deadline it SHALL kill
the copy process and wait briefly for it to exit. Once reaped, its partial state is removed; if it
is still stuck, a separate thread reaps it and the partial state is retained. The attempt records
`state not kept: over the 600 s limit` in its diagnostics. After the engine stops, the
supervisor SHALL settle within 600 seconds after the engine stops, using its last confirmed
checkpoint publication. An incomplete publication may finish later: its atomic pointer always
names a complete synced snapshot, so a later resume may use that newer snapshot safely.

#### Scenario: State copy exceeds its deadline
- **WHEN** copying `/job/state` takes longer than 600 seconds
- **THEN** the copy is killed, its partial state is removed if it exited, and the attempt's diagnostics carry the note
- **AND** a previously passed outcome becomes an error carrying the note; other outcomes retain their outcome

### Requirement: Bound copied state size
A selected `/job/state` copy SHALL count extracted bytes against a shared 64 GiB cap.
When the cap is exceeded the runner SHALL kill the copy, record `state not kept: over 64 GiB`, and discard the
partial state after its process exits. If it does not exit promptly, the partial state stays
protected while a separate thread reaps the process.

#### Scenario: State copy exceeds its size cap
- **WHEN** a copied state grows beyond 64 GiB
- **THEN** the copy is stopped and its attempt's diagnostics record the size cap

### Requirement: Exact named failure
Named must-fail expectations SHALL match the violated property-name field in a supported checker diagnostic, never surrounding diagnostic words or source locations.

#### Scenario: Expected name appears in diagnostic scaffolding
- **WHEN** the expected property is Invariant and the checker reports that invariant Safety is violated
- **THEN** the outcome is unexpected

### Requirement: Preserve legacy admission demand
A queued TLA job restored without a retained selected size SHALL recover that size from its ledger demand before admission.

#### Scenario: Upgrade a queued job
- **WHEN** an older queued record has no optional client size and its ledger retained Medium
- **THEN** the job is admitted as Medium and uses that size's time cap

### Requirement: Independent cap enforcement
Output backpressure SHALL NOT prevent stopping the engine at its cap or writing final facts. Forwarding SHALL use bounded memory and a bounded final drain; truncated streaming SHALL be recorded while preserving the full engine log.

#### Scenario: Blocked stdout
- **WHEN** the engine emits more than the supervisor stdout pipe can hold and the reader stops draining it
- **THEN** the supervisor stops the engine at its cap and saves final facts without waiting for the reader

### Requirement: Fresh explicit attempts
Resubmitting noncacheable TLA content SHALL preserve the content id and commit a distinct attempt identity before admission. Recovery and every log interface SHALL address that identity, including after previous attempt retention.

#### Scenario: Resubmit an ended error
- **WHEN** an error result is resubmitted and the coordinator restarts before admission
- **THEN** a new attempt executes instead of replaying the ended attempt

#### Scenario: Recover current attempt after retention
- **WHEN** the runner settles a resubmitted attempt before the coordinator saves its observation and the attempt is evicted at restart
- **THEN** the coordinator recovers that attempt's retained outcome rather than an earlier attempt's outcome

### Requirement: Pause at the running time cap
After its cap a TLA supervisor SHALL wait for the next complete checkpoint without
resizing. The supervisor SHALL start the engine with a checkpoint interval of a fifth
of the running time cap, rounded to whole minutes, at least one and at most ten, so
that a job has several checkpoints before its cap; the interval SHALL NOT be part
of the content id. tlx SHALL wait at most that interval plus one minute from the cap's
first observation with a running engine, then stop using its latest verified snapshot and report its
identity and age, or an explicit error if none exists. Settlement SHALL release
CPUs and memory and retain the checkpoint on its host. A completed engine verdict
SHALL win over a pending pause.

#### Scenario: Cap reached
- **WHEN** the checker completes its next checkpoint after the cap
- **THEN** it stops, the job pauses, and its final queue probe is reported

#### Scenario: Interval follows the cap
- **WHEN** a job is admitted with a running time cap of 5, 30 or 180 minutes
- **THEN** the engine checkpoints every 1, 6 or 10 minutes respectively, and a cap of any size never gives more than 10

#### Scenario: Layout restart
- **WHEN** tlx removes a completed checkpoint while widening its state layout
- **THEN** the supervisor retains its verified snapshot and waits within the grace for the next complete snapshot

#### Scenario: Grace exhausted
- **WHEN** the next tlx checkpoint does not arrive within the grace
- **THEN** the supervisor stops and reports which verified checkpoint was kept and its age, or explicitly reports that no complete checkpoint was retained

### Requirement: Explicit checkpoint recovery
`wrq tla resume <id> [--size S] [--timeout T] [--memory G]` SHALL requeue a resumable job first,
with a fresh attempt identity and a copy of its kept checkpoint on the same host. Failed recovery
SHALL leave the job paused with a reason and preserve the original checkpoint.

#### Scenario: Resume after restart
- **WHEN** a paused job is resumed and the coordinator restarts before admission
- **THEN** the fresh attempt recovers the kept checkpoint without replaying the previous result

#### Scenario: Reboot or OOM
- **WHEN** a TLA attempt dies
- **THEN** a complete checkpoint remains resumable; without one an explicit error or OOM is reported

#### Scenario: Output copy fails
- **WHEN** copying an ended attempt's state out of its container fails
- **THEN** no new checkpoint snapshot is published from that incomplete copy and an earlier kept checkpoint remains intact

#### Scenario: Settlement interrupted by reboot
- **WHEN** a checkpoint was published before reboot interrupted attempt settlement and its copied outputs are lost
- **THEN** settlement recovers the checkpoint and known running time from the snapshot's durable metadata

#### Scenario: Maintenance settles before observation
- **WHEN** runner maintenance publishes a checkpoint before the coordinator observes the ended attempt
- **THEN** the archive sweep retains that current attempt's snapshot until its outcome is observed

#### Scenario: Fresh attempt engine fault
- **WHEN** an engine faults after a checkpoint in an attempt that was not resumed
- **THEN** the outcome remains error with exit 70 and the engine reason in words; a kept checkpoint does not turn it into a pause

### Requirement: Paused client report
Wait SHALL return immediately with exit 75 for a cap-paused job and a stderr line containing the cap,
probe and resume command. OOM SHALL retain exit 137 and suggest higher resources for TLA.

#### Scenario: Paused wait
- **WHEN** an agent waits for a job paused at its cap
- **THEN** the retained log is replayed and the command exits 75 with resume instructions

### Requirement: Verified tlx checkpoints
The supervisor SHALL copy each observed committed tlx checkpoint into an attempt snapshot,
verify the source inventory, sizes and identities, and sync the copy before publishing its pointer.
Copying SHALL not block the engine control loop's heartbeat, disk-cap or pause and time-cap checks.
It SHALL preserve the previous verified snapshot until replacement succeeds. Settlement SHALL
remain idempotent, and explicit resume SHALL recover from the kept snapshot.

#### Scenario: Incomplete replacement
- **WHEN** checkpoint files disappear or change while the supervisor copies them
- **THEN** the replacement is rejected and the previous verified snapshot stays selected

#### Scenario: Final directory publication
- **WHEN** tlx publishes its complete final checkpoint directory
- **THEN** the supervisor verifies and preserves it before stopping, independently of the completion log line

### Requirement: Record the level series
The supervisor SHALL record new deeper level ranges and ten-second heartbeat samples in a
durable database while the checker runs. Each sample SHALL include running and wall time, the
latest counters, progress resolution, cgroup memory, checker RSS and bounded metadir and
checkpoint disk measurements. It SHALL mark unavailable or incomplete measurements.

#### Scenario: Progress spans several levels
- **WHEN** a progress line first reports a depth more than one level beyond the previous level
- **THEN** one sample records the covered range and the distinct-state growth without distributing it among levels

#### Scenario: Long level
- **WHEN** no deeper level appears for ten seconds
- **THEN** a heartbeat records the latest counters and resources

#### Scenario: Resume a paused check
- **WHEN** an attempt resumes a retained checkpoint
- **THEN** its series includes the earlier samples, marks the resume and continues running time and the level baseline

#### Scenario: Resume after a failed recovery
- **WHEN** a recovery fails and a later attempt resumes the same kept checkpoint
- **THEN** the later series retains samples and resume markers from the failed recovery as well

#### Scenario: Interrupted attempt
- **WHEN** the supervisor or container is killed after committed samples
- **THEN** the runner can read those samples after observing the stopped attempt

#### Scenario: Series reaches its limit
- **WHEN** the series exceeds its record limit
- **THEN** older adjacent records are merged and the affected ranges and resume counts remain marked
