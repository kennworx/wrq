## MODIFIED Requirements

### Requirement: Outcome codes
Container exit codes SHALL pass through; oom/timeout/cancelled/error SHALL use 137/124/130/70,
paused TLA jobs 75, and usage/connection faults 64/69. Every outcome SHALL have an explicit stderr
explanation. A cap-pause report SHALL include the cap, the queue probe when available, and the resume
command. TLA OOM SHALL suggest the next size, using resume when a checkpoint exists and submit otherwise.
At big, a time-cap pause SHALL advise a longer timeout and OOM SHALL advise a higher memory override.
For a checkpoint written by TLC, resource advice SHALL be a longer timeout or higher memory, never
another size. A report that advises resuming SHALL say how many workers the resumed run uses: the
count fixed by the TLC checkpoint, or one per CPU of the size for tlx.

#### Scenario: Already at big
- **WHEN** a big TLA job pauses at its time cap or ends OOM
- **THEN** the report advises increasing timeout or memory respectively

#### Scenario: Memory limit
- **WHEN** a container job ends oom
- **THEN** run and wait exit 137 and advise resubmitting with a higher memory limit

## ADDED Requirements

### Requirement: Paused check next action

For a paused check, CLI `status <id>`, text `ls --paused`, and the exit explanation for `run` and `wait` SHALL report on separate lines what stopped the check, the job owner and submitting worktree, the next command, and what happens without action. Plain text `status` and `ls` SHALL keep the job row and add the same four lines. Text `ls --paused` SHALL include checks stopped at a cap; `ls --json --paused` SHALL retain its existing selection.

#### Scenario: A check stops at its time cap

- **WHEN** a model check stops at its time cap with a kept checkpoint
- **THEN** its report names the cap and recorded running time, and suggests a concrete longer timeout and compatible size
- **AND** the checkpoint stays available while the job is paused, although logs may expire

#### Scenario: A check is interrupted

- **WHEN** a check is interrupted and stays paused with a checkpoint
- **THEN** the report names the reason and prints a command to resume with the saved settings

#### Scenario: A resume fails

- **WHEN** a resume fails and the job stays paused with a checkpoint
- **THEN** the report gives the cancellation command instead of retrying the resume
- **AND** for a medium or big job the detailed report suggests a fresh run at a smaller size only after cancellation
