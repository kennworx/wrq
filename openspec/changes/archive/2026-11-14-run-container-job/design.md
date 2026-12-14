## Decisions

- The runner accepts a `ContainerJob`, assigned CPU ids and an already unpacked job tree. The
  caller serializes mutations, polls active jobs and calls maintenance every few minutes. The
  tree remains on the host; no connection or background client process owns the containers.
- Local Docker CLI commands have a ten minute bound and receive arguments directly. Compose
  runs detached with the core's generated override, under a name derived from host and job id.
  Services cannot restart automatically, have exactly one replica, and use json-file logging
  without a TTY to preserve the two output streams. Compose 2.24.4 or newer is needed for
  `!override`, which replaces persistent-volume and logging declarations without merging options.
- JSON attempt records are atomically replaced and synced. Save before start, before stop, before
  cleanup and after cleanup. Restart observes containers rather than starting them again. A saved
  stop reason wins over the exit code produced by stopping. A changed Linux boot id means
  `error: host restarted`. Missing containers mean an error, with no retry.
- Declared persistent volumes become external compose volumes, created with source labels first.
  Per-run resources carry host, job and creation time labels. Cleanup and orphan sweeping select
  only host/job-labelled resources; persistent volumes are excluded. Removing persistent volumes
  when a source disappears needs the later coordinator's source inventory.
- Output paths are relative to the main service's working directory. Paths escaping their root
  or overlapping another output are refused. Docker copies outputs before container removal.
  A fresh `outputs` directory makes copying idempotent after an interrupted copy. Missing outputs
  turn a passed job into error; an existing failure/stop outcome is kept with a diagnostic.
- Docker timestamps and stream-specific replay counts prevent duplicate lines on recovery.
  Records are interleaved by time. Retention retains the head and tail plus an omission marker;
  replay counts and parsed step events are independent of log truncation.
  Both streams are drained concurrently with bounded buffers, including a bounded head and tail
  for a single oversized line. A partial live line advances its cursor only when complete.
- The runner samples aggregate CPU and memory and retains observed peaks. These are sampled peaks,
  not the kernel's historical maximum between polls. The caller chooses the polling frequency.
- Maintenance recovers attempts, sweeps unknown/ended labelled resources after a grace period,
  and evicts finished attempts oldest first by age or low free disk. Active attempts are excluded.

## Verification

Local Docker tests inspect actual cpuset and memory, exercise outcomes and cleanup, survive a runner
restart, and verify stdout/stderr and declared outputs. Pure tests exercise markers, caps and
retention decisions. Run clippy, the project gate and format in that order.
