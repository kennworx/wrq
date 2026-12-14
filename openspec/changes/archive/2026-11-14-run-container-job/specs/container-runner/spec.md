## ADDED Requirements

### Requirement: Execute one admitted container job
The runner SHALL execute an admitted container job as a detached compose project under a unique
host/job name with the generated override, without automatic retry. Every started service SHALL
have its assigned cpuset, CPU and memory limits. Declared persistent volumes SHALL be created
before start with source labels and preserved after the job; per-run resources SHALL be labelled.

#### Scenario: A limited job exits
- **WHEN** the admitted main service exits zero or nonzero
- **THEN** the attempt ends passed or failed with its exit code, after declared outputs are copied
- **AND** labelled containers, networks and per-run volumes are removed

### Requirement: Observe and stop an attempt
The runner SHALL expose Queued, Running, Stopping and Ended states. It SHALL distinguish passed,
failed, oom, timeout, cancelled and error. A timeout SHALL be clamped to the host cap. Timeout and
cancel SHALL send TERM followed by KILL after grace. OOM SHALL not cause an automatic retry.
CPU and memory samples, observed peaks and the time of the last output SHALL be retained.

#### Scenario: Stop survives restart
- **WHEN** the runner restarts after saving a timeout or cancel reason
- **THEN** it observes/stops the existing attempt and preserves that reason over the stop exit code

### Requirement: Recover and sweep safely
Startup SHALL settle persisted attempts from containers and files, idempotently. A host reboot
SHALL end an active container attempt with error: host restarted. Maintenance SHALL sweep only
this host's labelled resources for unknown or ended jobs after the orphan grace period.
Persistent volumes SHALL be excluded from this sweep.

#### Scenario: Repeat recovery
- **WHEN** an ended attempt is observed again
- **THEN** its outcome and end time do not change, and interrupted cleanup can be repeated

### Requirement: Preserve output with retention
Stdout and stderr SHALL remain distinct timestamped records that can be interleaved. Ruex step
markers SHALL be recognized. A capped log SHALL keep its head and tail and an omission marker.
Retention SHALL evict only finished attempts, oldest first, when their age expires or free disk
is below the host floor.

#### Scenario: Long output survives recovery
- **WHEN** a log exceeds its cap and the runner restarts
- **THEN** retained head/tail records remain and replay does not duplicate recorded output
