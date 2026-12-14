## Context

At pinned tlx revision e80ee4f24cba9bb0bb109db5813c58c693e4ce7d,
`tlx-runtime/src/explore/checkpoint/write.rs` closes and syncs the checkpoint
files and MANIFEST before `DirCommit::commit` renames `checkpoint.tmp` to
`checkpoint`. `tlx-cli/src/recovery.rs` prints completion after that commit.
Published files are immutable; later checkpoints and layout restarts replace or
unlink them. A log line alone does not identify files that still exist.

## Decisions

Observe the final directory rather than waiting for a completion log line. Record
its complete file inventory (names, sizes and inode identities), hard-link it to
staging on the same filesystem, then verify staging and the source against that
inventory. Recheck the directory identity to reject replacement during linking.
Only then publish a durable pointer to the new snapshot; keep the old snapshot
until publication succeeds. The committed engine directory is authoritative;
the supervisor does not duplicate tlx's binary MANIFEST decoder. TLC retains its
existing log-gated checkpoint selection because its files are updated in place.
On resume tlx writes under `recover/checkpoint`. Remember the copied input's
manifest and hold its inode open, so only a new publication is captured and inode
reuse after a layout restart cannot disguise one. Refused recovery never publishes
the copied input as a new attempt checkpoint; its original host snapshot stays kept.

The tlx cap waits up to eleven minutes for a newly observed snapshot: its default
checkpoint interval is ten minutes, with one minute allowed for writing. A shorter
grace could stop a Small job before its first checkpoint. Start that grace when
the supervisor first observes the cap with a running engine: Quint preparation
counts toward the cap but cannot create a checkpoint. TLC retains its existing
wait for a log-gated checkpoint rather than using possibly mutable files at grace
exhaustion. On tlx grace exhaustion use the latest verified snapshot, with its path
and age in the pause reason. No
checkpoint gives an explicit error. A completed engine verdict wins. Existing
host publication copies the selected files and metadata before cleanup; repeated
settlement reads that durable record. Resume copies those files into a fresh
attempt, preserving the original.

## Limitations

A checkpoint written and removed entirely between two supervisor observations
is never seen. Polling every 50 ms reduces that window but cannot eliminate it
without engine cooperation. Hard links require the snapshot and scratch paths
to share a filesystem. Engine corruption and in-place mutation of committed tlx
files are outside its publication contract; tlx validates the manifest and file
contents again on recovery.

## Verification

Fake engine regression: an initial checkpoint is removed during a layout restart;
a later completion line precedes the next directory's publication. Unit checks
exercise failed verification, replacement, deletion, grace fallback, absence and
completed verdict precedence. The existing real tlx pause/resume/retention test
and #60's Quint resume test remain the end-to-end checks.
Linux workspace fixtures copy Cargo's current supervisor binary into the checker
containers and assert the new cap facts, so they exercise this source rather than
the supervisor cached in the engine image.
