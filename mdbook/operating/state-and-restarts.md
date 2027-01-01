# State and Restarts

## Durable state and database format

The manager uses SQLite by default, with Postgres as an option. Both implement the same storage interface. Admission and settlement operate on a state value. Archives, logs and checkpoints stay on the host that owns them.

### Ledger and run history

#### `storage.relational-ledger`

SQLite and Postgres store queue, reservation and job records in typed columns and related rows, not serialized JSON payloads. Reading a job restores its ordered collections, including attempt history.

#### `storage.ledger-commit`

A failed SQLite ledger save leaves the last committed queue and job records intact.

#### `storage.ended-projection`

SQLite replaces an ended job's summary and ordered detail rows together. If a detail write fails, readers still see the previous summary and details.

#### `storage.ended-reads`

Ended-job lists and Stats read the projected fields and ordered rows without fetching full job records.

#### `storage.attempt-history`

After restart, the manager shows one exit record per attempt in attempt-number order, even if reports arrived twice or out of order.

#### `storage.run-history`

SQLite and Postgres keep one typed entry per run ID, newest first within each history key. Replacing a run replaces its level series in the supplied order.

#### `storage.fact-replay`

Both stores count a supervisor fact only once per attempt and sequence, even if compaction has already merged that fact into another level.

#### `storage.level-commit`

If SQLite cannot merge levels to stay within the series limit, it rolls back the append. Retrying the report must not duplicate levels.

#### `storage.fact-recovery`

After restart, the manager restores committed levels and asks the runner only for facts after the last stored sequence. An empty reply cannot erase those levels.

#### `storage.history-count`

For each project, job and configuration, retention keeps the newest `keep_runs` runs plus the latest complete run and the longest run, even if they fall outside that count.

#### `storage.history-space`

To meet the history `max_disk` limit, the manager drops unprotected level series before run entries, oldest first.

### Metric store

#### `storage.sample-separation`

The manager writes raw container samples to `samples.sqlite` beside the ledger, not into the job's saved state. Samples remain readable by job and container after restart.

#### `storage.sample-rows`

The metric store preserves optional counters and stores host pressure intervals as ordered rows for each sample. Samples with the same timestamp keep their own intervals.

#### `storage.sample-commit`

The SQLite metric store commits a sample batch in full or not at all. A rejected batch leaves earlier samples intact.

#### `storage.sample-rollup`

The metric store replaces expired raw samples with one-minute rollups in the same transaction. It rolls up only complete minutes and merges late samples into the existing minute.

#### `storage.metric-windows`

The manager applies its current raw-sample and rollup retention windows independently. A later pass deletes rollups past their own window.

#### `storage.clickhouse-columns`

When configured, the ClickHouse writer uses native columns and arrays of tuples for container samples and runner usage, not JSON record columns.

#### `storage.clickhouse-compatibility`

The writer rejects incompatible ClickHouse columns, table engines or sort keys before creating or changing tables.

### Database compatibility

#### `storage.fresh-ledger`

Schema 23 requires a fresh ledger. SQLite refuses older, unversioned nonempty and newer ledgers without modifying them or checkpointing an old write-ahead log.

#### `storage.postgres-compatibility`

The Postgres store refuses to open when a legacy ledger table shadows the current schema on the search path.

#### `storage.startup-preflight`

A combined service or pool manager checks its local databases before creating any missing ones. An incompatible ledger, metric store or local runner store stops startup without modifying the old database.

#### `storage.runner-preflight`

A standalone runner rejects incompatible attempt and volume reservation databases before opening its socket or creating an event log. A managed runner also refuses an incompatible event log without modifying it.

The attempt database (`attempts.sqlite`, schema 3) holds accepted starts, their sequence numbers and the manager's retention snapshot alongside attempt facts and logs. A repeated snapshot leaves unchanged rows alone.

**Use fresh state when upgrading from attempt schema 1 or 2.** Drain the queue, finish or cancel paused jobs and verify cleanup before stopping the services. Follow [Switching from an older database format](pool-operator.md#switching-from-an-older-database-format). The manager, launcher, runners, watchdogs and model supervisors must agree on the new formats. There is no import of old files.

Startup reports, update decisions, placement leases, image records, forge registrations and supervisor results use typed SQLite columns and related rows. Keep the watchdog and runner on the same private lease directory. Copy a published checkpoint as a unit, including its databases and the generation they name.

Regenerate any image adoption approval with `wrq images prune --adopt-unlabelled --preview-file approval.sqlite` before using `--from-preview`. The `--json` option still prints JSON.

### Splitting compatible state

#### `storage.split-preservation`

`wrq split-state` copies a compatible stopped installation without changing the source. The pool keeps queue order, holds, history and samples, and adopts running containers with their original reservations.

#### `storage.split-publication`

`wrq split-state` never publishes `READY` for an incomplete, unsafe or corrupt copy, and never overwrites a completed output.

#### `storage.split-image-fence`

The split manager refuses to start with image fencing enabled if imported jobs lack the reservations they need to run.

### Schema changes and rollback

#### `storage.schema-confirmation`

An update that changes the ledger schema waits for explicit confirmation before backup or activation. Automatic updates cannot supply that confirmation.

#### `storage.schema-selection`

At startup and fallback, the launcher skips builds older than the committed ledger schema without marking them bad. It includes commits still in the SQLite write-ahead log.

#### `storage.schema-backup`

Before starting a build that raises the schema, the launcher saves a standalone SQLite snapshot in `backup-pre-schema-<n>/`. It keeps the latest three managed snapshots and blocks that start if it cannot publish the backup.

#### `storage.schema-publication`

The launcher publishes a schema change only from a working copy that reached the requested schema. An early exit, stale readiness report or concurrent change to the original leaves the live ledger in place.

#### `storage.schema-rollback`

Manual and automatic rollback can switch to a predecessor only if it supports the exact committed ledger schema. Rollback never restores a backup or changes the schema.

If an update fails after publishing a schema the launcher cannot read, the launcher leaves the ledger and the runner update intent in place. Start the service with a **launcher image that supports the committed schema**. Installing a compatible runner under `versions/` alone won’t work: the launcher must record the failure first.

Check the launcher’s message before restarting:

- **`committed fallback could not start`**: the launcher can’t use the image’s runner while this fallback is active. If the selected runner is too old for the ledger, install an eligible volume runner that supports the committed schema and honors any known-good build pins. Choose a version at or above the active fallback’s `ordering_boundary` in `startup-fallback.sqlite`. Successive fallbacks keep the original boundary, not the most recent failed version. Restart with the compatible launcher.
- **`does not match predecessor schema`** with exit status 70: the launcher recorded the refusal and closed the runner update intent. Start the service again to select a compatible runner.

### Choosing a procedure

The launcher safeguards do not convert an older ledger to schema 23. Use the [offline cutover](pool-operator.md#switching-from-an-older-database-format) for old state, or [split a combined state](pool-operator.md#split-a-combined-state) to change only the layout. See [manual rollback](runner-maintenance.md#stopped-runner-backup-and-manual-rollback) before restoring a backup and [telemetry and disk limits](scheduling.md#admission-by-measured-demand-and-pool-load) for sample retention settings.

## Checkpoints and input retention

### Checkpoints and logs

#### `storage.checkpoint-references`

The manager sends each runner its host's checkpoint references, including active attempts awaiting observation. It retires the old reference after a successful resume or cancellation of the paused job.

#### `storage.checkpoint-protection`

The runner keeps a referenced checkpoint and its inputs even after log expiry. An accepted start protects a newly published checkpoint before observation; omission from an older snapshot cannot retire it, even across restarts.

#### `storage.checkpoint-retirement`

Once the manager explicitly retires the attempt after final observation, historical checkpoint metadata no longer blocks pruning the checkpoint and its inputs.

#### `storage.log-expiry`

The runner expires logs only for old, cleaned attempts whose end the manager has confirmed. It commits exit and step records to `expired.sqlite` before removing the live attempt and logs. A missing live attempt alone does not prove expiry.

#### `storage.retention-refresh`

A late log-expiration update cannot change a paused job's checkpoint or undo a final outcome, including cancellation followed by a manager restart.

The manager checks retention every five seconds. When a runner has no live attempts and its retention snapshot is unchanged, the manager resends the snapshot once a minute to detect late log changes and expiry. A changed snapshot, a failed delivery or a new runner instance triggers a retry at the next check.

The manager skips retention snapshots and log refreshes for disconnected QUIC and Iroh runners. It continues checking other hosts and resumes at the next check after a runner reconnects.

If a runner loses a completed or paused attempt after a storage rebuild, the manager keeps its local copy and logs. It checks for the missing record in the regular retention batch instead of repeatedly fetching the full attempt. It checks again when the record returns, the runner changes or the runner publishes an expiry marker. A missing record alone never expires logs or releases a reservation.

### Input archives

Archive publication and pruning exclude each other. Other attempts can still be observed during an image build.

An idle pool manager rechecks unchanged input archives and checkpoints once a minute. It scans sooner if job references or retention settings change, an input reaches its retention age or the previous scan failed.

#### `storage.archive-sharing`

Jobs with identical input share one tree and `.tar.gz` archive. The sweep keeps both while any queued, held, running or resumable job references them.

#### `storage.archive-expiry`

Unreferenced inputs become eligible for removal at `retention.archives`, even if the runner still retains the ended attempt.

#### `storage.input-independent-reads`

An ended job's page, retained log and history remain readable after its inputs are removed.

#### `jobs.cancel-during-build`

Cancelling an unrelated attempt does not wait for an image build or archive publication to finish.

## Host loss and recovery

- **Legacy host loss.** A silent host is marked down; queued jobs move to other eligible hosts, and a pinned TLA run waits for its host. A running job is kept as `lost contact` until a runner answer or an expiry tick. The first tick at or after the grace deadline while the host is silent or down ends it `error: host lost`. A reply processed first wins even at or after the deadline: a still-running attempt keeps its reservation rather than opening room for a second job. If both events have the same timestamp, processing order still decides.

  After expiry the outcome stays final and the reservation stays held until cleanup or proof the attempt never started. A returning host with unresolved shared tests-pool capacity takes no new placements. When a job observation or load-freeze recovery reply from the owning runner proves the attempt ended and was cleaned, clearing the last shared hold makes the host available in that same reply. This path never requeues a job.
- **Fenced host loss.** An opted-in placement can be taken back after the execution lease and grace, or after loss of an unlaunched preparation. The manager restores the original queue entry under a fresh attempt identity and holds the old host's reservation until cleanup proof. A successor waits for a runner that supports fenced successors; loss at the configured limit is terminal. Other placements keep legacy handling.

### Host reboots

#### `jobs.interrupted-container`

A running container job whose containers disappeared in a reboot ends with `error: interrupted by a host restart` (exit 70). The manager does not restart that attempt.

#### `jobs.reboot-queue`

After a reboot, waiting jobs retain their queue order and start as interrupted attempts release capacity.

#### `jobs.reboot-checkpoint`

A TLA run interrupted by a reboot pauses if it has a complete checkpoint. Jobs already paused retain their checkpoints.

## Restart and orphan cleanup

### Service recovery

#### `jobs.recovery-status`

While the combined service is `Recovering`, `wrq status` lists the saved jobs and reports how many running jobs it has checked. The notice disappears when reconciliation finishes.

#### `jobs.runner-recovery`

Jobs run in sibling containers that survive a `wrq-runner` restart. On startup the runner checks saved attempt records against the engine, adopts surviving containers by identity and records the outcomes of exited ones.

#### `jobs.manager-recovery`

On restart, the pool manager asks the recorded host about each committed admission. It recovers running and finished attempts without sending another start.

### Orphan sweeps

See [attempt identities and ledger ownership](../using/attempts.md) for how the runner distinguishes a retry from an earlier attempt.

#### `jobs.sweep-retry`

The runner sweeps at startup and periodically thereafter, normally every few minutes. A temporary engine failure triggers a retry rather than ending the service.

#### `jobs.orphan-scope`

The sweep removes only nonpersistent containers, networks and volumes labelled for this runner and host, belonging to ended or unknown jobs. It leaves unlabelled resources and live attempts alone.

#### `jobs.orphan-grace`

The orphan grace period starts at resource creation or the recorded job end, whichever is later.

#### `jobs.orphan-coverage`

For an accepted start with no local record, omission from a manager snapshot permits cleanup only if the snapshot covers that start number on this runner instance and no checkpoint reference protects it.

#### `jobs.orphan-identity`

The sweep removes networks by their full inventoried IDs and rechecks named volumes before removal. A replacement volume with a different owner survives.

#### `jobs.unreadable-attempt`

The runner suspends orphan cleanup when attempt state is unreadable. It cannot treat an invalid record or a symlink as proof that an attempt is gone.

#### `jobs.scratch-cleanup`

The runner keeps scratch data until attempt cleanup and volume removal finish, including when removal must be retried after a restart.

#### `jobs.volume-reuse`

Before allowing new attachments, the runner restores the volume names in the reservation store. A reservation blocks reuse of its name, not unrelated volumes. The removal path currently holds new reservations in memory only, so those holds do not survive a restart.

#### `jobs.volume-generation`

Only the matching reservation generation can release a volume name. Even after restart, a stale release cannot clear a newer reservation for the same name.

### Runner records

#### `storage.attempt-replacement`

The runner replaces an attempt's typed fields, ordered child rows and logs together. A failed log write leaves the previous attempt and logs intact.

#### `storage.volume-commit`

The reservation store commits a volume name and its ownership evidence together. A failed write cannot create a partial reservation or lose an existing one.

#### `storage.event-replay`

The runner event log stores log lines as separate rows and preserves their order and duplicates across restart. Acknowledging or pruning an event also removes its lines.
