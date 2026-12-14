## Decisions
- Accumulate supervisor execution time across attempts, excluding queue and pause intervals.
  An explicit timeout must exceed the known running time, as in tlcq. Keep the ten-minute checkpoint interval;
  wait for its completion message after the cap. A completed checker verdict wins a race with it.
- Snapshot a completed checkpoint on the owning host before removing containers. Recover from a
  copy in a fresh attempt. Retain the snapshot while the job references it, even across failed
  resumes, OOM, coordinator restarts and attempt retention. Also retain the current attempt's
  snapshot until the coordinator observes its outcome; maintenance can settle it first.
  Remove unreferenced snapshots after that observation.
  Snapshot metadata is published with its files and both parent directories are synced; recovery
  can finish an interrupted settlement and preserve known running time even when the attempt's
  copied outputs were lost.
- Cap pauses use the coordinator's Paused phase and outcome (exit 75). Runner attempts are ended
  and cleaned. Failed resume execution returns to paused with the saved reason. OOM with a kept
  checkpoint is also paused, retaining the OOM outcome and exit 137; without one it is ended.
  A host restart with a checkpoint pauses; an ordinary engine fault stays error even with a
  checkpoint. Reasons use words, without debug-formatted state or outcome values.
- Resume goes ahead of ordinary queued jobs, while existing CPU, memory and lending constraints
  still apply. Size selects CPUs and default cap/memory; explicit overrides persist for later resumes.
  At big, the CLI advises increasing timeout for a cap pause and memory for OOM.
- TLC recovery retains its original thread count and fingerprint function. tlx uses the new CPU
  count. Both keep the engine identity from submission.
- The probe compares final queue/distinct counts and queue growth since the first progress
  sample of this attempt. It reports unknown growth with fewer than two samples; thresholds
  are 40% queue/distinct or 10% queue growth/distinct. It never changes resources.
- Protocol 3 carries the new paused variants; protocol 2 replies encode paused as exit 75 on Ended.

## Verification
Public coordinator requests verify admission release, validation/rollback, attempt identity and
restart. CLI fixtures verify overrides and exit 75. A real Docker tlx fixture uses the engine's
testing-only checkpoint interval environment variable to exercise pause/recovery promptly.
