## MODIFIED Requirements
### Requirement: Outcome codes
Container exit codes SHALL pass through; oom/timeout/cancelled/error SHALL use 137/124/130/70,
paused TLA jobs 75, and usage/connection faults 64/69. Every outcome SHALL have an explicit stderr
explanation. A cap-pause report SHALL include the cap, queue probe and resume command. TLA OOM
SHALL suggest the next size, using resume when a checkpoint exists and submit otherwise. At big,
cap pauses SHALL advise a longer timeout and OOM SHALL advise a higher memory override. A job whose
checkpoint TLC wrote SHALL be advised a longer timeout or a higher memory override at every size,
never another size. A report that advises a resume SHALL say how many workers the resumed run uses:
the TLC checkpoint's count, or one per CPU of the size for tlx.

#### Scenario: Already at big
- **WHEN** a big TLA job pauses at its cap or ends OOM
- **THEN** the report advises increasing timeout or memory respectively, instead of repeating --size big

#### Scenario: TLC checkpoint at small
- **WHEN** a small TLC job pauses at its cap with a checkpoint written by 4 workers
- **THEN** the report advises `--timeout <longer>` and says it continues with 4 workers, the count its TLC checkpoint fixes

#### Scenario: Memory limit
- **WHEN** a container job ends oom
- **THEN** run and wait exit 137 and advise resubmitting with a higher memory limit

## ADDED Requirements
### Requirement: Workers in status
`wrq status` SHALL show a running TLA or Quint job's engine workers against the CPUs it holds, as "workers N of M CPUs", and `--json` SHALL carry them as `progress.workers`.

#### Scenario: A TLC run on more CPUs than workers
- **WHEN** a TLC job resumed from a 4-worker checkpoint holds 12 CPUs
- **THEN** its status line ends with "workers 4 of 12 CPUs"
