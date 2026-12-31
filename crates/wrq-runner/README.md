# One host's container runner

`Runner` executes an admitted `wrq_core::ContainerJob`; it does not admit jobs or own a queue.
It requires Linux or macOS, local Docker (Docker Desktop on macOS), Compose 2.24.4 or newer,
GNU `timeout` on PATH and POSIX `df`. On macOS, install Homebrew coreutils and expose its
unprefixed commands as described in [the acceptance prerequisites](../../mdbook/development/acceptance.md).

The service owns one runner and serializes its calls:

1. Open durable attempt storage with `Runner::new(root, config)`. This recovers saved attempts,
   repeats interrupted cleanup, sweeps old orphans and applies result retention.
2. Call `start(RunRequest { ... })` with a fresh lowercase id, an unpacked job tree, its parsed
   declaration, assigned CPU ids, arguments and source. Keep the job tree available on this host
   for the attempt's lifetime. Start returns a running attempt or a persisted start-error outcome.
3. Call `poll(id)` regularly to capture logs/resources and enforce timeouts. Poll frequency sets
   the observation delay and the precision of sampled CPU/memory peaks. `cancel(id)` stops an
   active attempt with the configured grace period. Neither method starts another attempt.
4. Call `maintain()` every few minutes for recovery, orphan sweeping and result retention.

`start` creates volumes and builds synchronously, within the ten minute command bound. While it
runs, a service that serializes all calls cannot poll, cancel or enforce timeouts for other jobs.
The attempt's timeout clock starts before volume creation and the build. The service integration
must account for this limitation when choosing how to drive the runner.

On Linux, an in-process observer samples readable cgroup v2 `memory.events` counters every 2 ms.
Containers are created and registered before start; positive `oom_kill` evidence is synced under
`directory(id)/oom/<container-id>` and survives recovery and cgroup removal.
Snapshots are staged, synced and atomically published; readers ignore staging files and ensure
the publication directory is synced before accepting a positive snapshot. It supplements Docker's
`OOMKilled` flag; plain exit 137 remains failed, and saved timeout/cancel reasons win. Observation
is best-effort: unavailable cgroups (including Docker Desktop), missed short-lived cgroups and
observer outages retain Docker-only behavior. It needs no extra privileges, mounts or runtime
changes. Dropping the runner stops and joins its observer; retention removes the evidence files.

`attempt(id)` reads state and sampled facts; `logs(id)` returns bounded timestamped records with
stdout/stderr distinct and an omission marker when needed. Partial live lines are emitted once
complete; the time of their output is still observed. Oversized single lines retain their head
and tail. Docker's backing logs remain available for recovery until container cleanup.
`log_page(id, after)` returns output after a cursor, with a notice for each newly omitted interval
and a cursor that acknowledges those gaps. Normal retention syncs an expiration marker before
deleting an attempt; log pages then report expiration, while unexpected missing files remain
storage faults. Expired ids cannot be used for another attempt.
The reader uses Docker's framed logs API through `docker system dial-stdio`, preserving message
boundaries until timestamp prefixes are removed. A daemon continuation message does not insert
its timestamp into the job's text; timestamps printed by the job itself remain untouched.

`directory(id)/outputs/` holds declared outputs. Paths escaping that directory or overlapping
another declared output are refused. A missing output turns a passed job into error, or adds a
diagnostic to an existing failure/stop outcome. Finished attempt retention removes the attempt
directory (state, override and outputs). The caller owns the unpacked input tree's storage.
Cleanup of an ended TLA or Quint attempt removes the directories of its copied `outputs/state`
(scratch, recover, emit) and keeps the files there; the checkpoint is published apart from them.

Declared persistent volume entries are logical compose names. External entries retain their
resolved Docker names; per-run entries made persistent get stable names matching the logical
names. Created persistent volumes carry source labels and are excluded from job cleanup and orphan
sweeping. The coordinator's source inventory must decide when a source is gone; the runner never
guesses that from a client worktree path. Undeclared external resources remain externally owned.

A copy of `/job/state` has a 600-second deadline; the runner kills a copy that exceeds it and waits
briefly for it to exit. Once reaped, the partial state is removed; a copy still stuck is reaped on a
separate thread and its partial state retained. Such an attempt is excluded from automatic retention
because the runner cannot safely confirm the writer is gone after restart. The attempt records
`state not kept: over the 600 s limit`. The deadline is a named constant until host configuration
is wired through to the runner. State copies also have a 64 GiB cap, checked once per second and
again on completion. The copy can exceed the cap by roughly one polling interval of writes (about
125 MiB at 125 MiB/s); an over-limit copy is killed and its state dropped with a diagnostic.

TLA supervisors wait for the next complete checkpoint after the running time cap.
For tlx the grace is the checkpoint interval plus one minute for writing. The interval is a
fifth of the running time cap in whole minutes, from one to ten (Small: 1, so a grace of two
minutes; Big: 10, so eleven), so every job has several checkpoints before its cap.
The supervisor observes tlx's final `scratch/checkpoint` directory (`recover/checkpoint`
on resume), published by the engine
after its files and MANIFEST are closed and synced. It hard-links that immutable file set into
an attempt snapshot on the same filesystem, verifies file names, sizes and inode identities
against the source inventory and rechecks the directory identity before publishing a synced
snapshot pointer. Only then is the previous snapshot removed. A layout restart may delete the
engine's files while the supervisor's links keep the latest verified checkpoint alive. At grace
exhaustion it stops with that snapshot; the pause reason identifies it and its age. Without a
complete checkpoint it stops with an explicit error. A completed engine verdict still wins.
TLC retains its log-gated checkpoint selection; its files are updated in place.
Resuming skips the copied input's manifest until tlx publishes a new checkpoint;
a refused recovery leaves the original host snapshot intact.

The supervisor polls every 50 ms: a checkpoint written and removed entirely between observations
cannot be retained. Snapshot verification relies on tlx's atomic directory publication and
immutable committed files, without duplicating its binary MANIFEST decoder. Recovery also
validates the engine's manifest and file contents. The same supervisor serves Quint jobs.

A capped attempt with a checkpoint reports `Paused` (exit 75) with final counters and a probe, and a
kind (`requested`, `cap`, `interrupted` or `resume_failed`: see the glossary's pause kind);
the coordinator shows the job as paused and releases its admission. Snapshots under `checkpoints/<attempt-id>` are
synced before container cleanup and survive attempt retention. `start_tla_from` copies one into
the new container; the coordinator retains both referenced snapshots and an active attempt's
snapshot until its outcome is observed. Host restart with a checkpoint pauses; other engine
faults stay error unless this was a failed resume. TLC recovery retains its original thread count
and fingerprint function; tlx uses the new admission.

The supervisor syncs sequenced level and heartbeat facts to `state/series.facts.jsonl`.
Observations copy this spool, and settlement retains it before container cleanup.
The coordinator owns the series database and supplies the baseline on resume;
checkpoints carry no series database. Readers ignore an incomplete final line.

All other resources created for the project carry job, host and creation-time labels. Networks,
per-run volumes, containers and built images have names isolated by the project name,
`wrq-<first 8 characters of the job id>` (`-<n>` for attempt number `n` from 1 on, so the second attempt is `-1`). The runner takes the name by
creating a volume of that name, labelled like the job's other resources and removed with them, and
reading its `wrq.runner` and `wrq.job` labels back, so a name another job has is never shared. The
prefix grows by a character while the name is taken, and then `_2`, `_3`, … follow a whole id. The full
id stays in the `wrq.job` label, and recovery finds resources by label. Cleanup selects by both host and
job labels; sweeping also waits for the orphan grace period. Anonymous image volumes are removed
with their labelled containers. The runner forces one replica, no restart policy, no TTY and a
readable logging driver. With the runner's host log mount, Podman writes one `k8s-file` log per
service under `/dev/shm/wrq/<runner id>/<job id>/`, capped at 64 MiB. Teardown (including cancel)
removes the files after collecting output and removing the containers. Maintenance also removes
orphaned log directories of this runner. A runner without the mount uses `json-file`; if the
engine refuses the driver or an option, the runner logs one warning and retries with `json-file`
until restart. Output still comes through the engine's logs API. The runner ties its stream counts
to the current engine file; after rollover it reads new records without replaying captured ones.
A rollover notice warns that output the engine already discarded may have been lost.

The runner records the exact IDs of images built by the project's services before starting
their containers and removes only those IDs. A build interrupted before the IDs are recorded
can leave labelled images behind: the orphan sweep records them in `sweep.log` and logs
`ambiguous, left in place` with the job and image IDs for manual removal. Image labels can be
inherited by another image, so preserving images the job did not build takes precedence over
automatic cleanup of an interrupted build. Recorded images still used by containers or dependent
images are retained for a later sweep.

`cargo nextest run -p wrq-runner` runs both pure tests and the local Docker acceptance tests. The
latter require the local daemon and network access to pull `alpine:3.20` when it is absent.

The named walking-skeleton checks 1 to 3 and their prerequisites are listed in
[the acceptance notes](../../mdbook/development/acceptance.md).

A runner whose `RunnerConfig::supervisor` names a `wrq` binary copies it over the image's
`/usr/local/bin/wrq` in every TLA and Quint job's container; `wrq runner` and `wrq serve` name
themselves on Linux. Linux workspace tests name Cargo's freshly built `wrq` the same way. Other
platforms use the image's supervisor; use `just ci test` to verify supervisor changes against
the current source in Linux.
