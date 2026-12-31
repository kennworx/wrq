# Runner maintenance

For a pool, follow the [service restart order](pool-operator.md#upgrades-and-config-changes).
For a combined service, check the selected manager with `wrq config show`
before you hold the queue. A hold prevents new admissions, not submissions.

## Guarded runner restart

#### `cluster.restart-protocol`

The guard requires protocol 6 on the running service and, in a pool, the
manager. It refuses incompatible versions before requesting a hold.

Waiting for CI jobs will not fix a protocol mismatch. Check the version
and ledger format first. For older databases, follow the
[offline cutover](pool-operator.md#switching-from-an-older-database-format).

On the Podman host, run `just runner-restart` as the account that owns the
unit. It uses that account's local Podman socket. Set `WRQ_RUNNER_CONTAINER`
or `WRQ_CI_SOCKET` if the container name or socket path differs from the default.

#### `cluster.restart-hold`

The guard takes or reuses a manual queue hold. It refuses to restart a host with active single-job CI runners or without a confirmed hold.

If it finds active CI jobs, leave the hold in place, let those jobs
finish and retry. Restarting the unit directly can interrupt active Docker
streams even if the new runner recovers the containers.

#### `cluster.restart-readiness`

The guard reports success only after confirming readiness and leaves the queue held.

Verify the running
build, loaded configuration and host identity before running `wrq queue release`
against the same manager.

## Stopped-runner backup and manual rollback

**Stop the runner and all other access to the ledger before replacing files.**
A SQLite lock does not prevent a file rename. Save `state.sqlite` and any
`state.sqlite-wal` and `state.sqlite-shm` files together, along with the
configuration and the version that can read the backup.

If a schema change fails, check the launcher's log or `versions/<version>/failed`
for the backup path. A pre-schema snapshot is a standalone SQLite database.
The launcher does not automatically undo writes made after that snapshot.

1. Preserve the current database and its sidecars as a separate set. Determine
   which writes a restore would discard before proceeding.
2. If you choose to restore, move the current set out of the way. Restore the
   complete backup set. Never pair a restored database with newer sidecars.
3. Check the restored schema against the image's `version --check` output and
   each eligible volume manifest. Keep the failed version marked, move other
   incompatible versions out of `versions/` and select a compatible image.
4. Restart and verify readiness, the queue and the recorded attempts before
   releasing admission. An older build cannot read a newer ledger just because
   it can start the service.

## Roll out the generic job image

Workflows that pull `ghcr.io/martynovs/wrq-job:current` follow the published
tag. The steps below control the host's own build for jobs that use its
alias instead. Keep the current content tag for rollback. On each target engine:

1. Build with `just ci image --build-only`. Read the candidate tag with
   `bash just/scripts/ci-pins.sh --job-image-tag`. A bare `just ci image`
   also moves the `current` alias, so it is not a staging command.
2. Test the candidate against the projects using the image. For wrq, copy
   `.wrq.toml` to `tmp/candidate.wrq.toml`. In `[jobs.gate]`, set `CI_BASE_IMAGE`
   in the `env` table to the full image reference printed by the build.
   Run `wrq run -f tmp/candidate.wrq.toml gate`.
3. Hold the queue and let image builds finish. Use
   `just ci image --promote <content-tag>` to record the selection and update
   both aliases. To roll back, promote the previous tag the same way.
4. Verify that `selected` and both forms of `current` (the host's full
   name and the short name) identify the same image. If promotion was interrupted,
   repeat it with the selected tag before releasing the hold.

## Clean up job images on a single host

#### `cluster.image-preview`

`wrq images clean-job-images` previews candidates without deleting anything.
It keeps configured images, images referenced by stopped or running containers
and images under claim or reservation.

#### `cluster.image-apply`

The CLI requests deletion only with both `--yes` and `--engine-quiescent`.
With either flag alone it still requests a preview.

#### `cluster.image-cleanup`

Apply selects candidates again, rechecks tags under lock and skips images
whose tags changed. A failed batch stays reserved without losing the report
of earlier removals.

Review the candidates before removing anything. Apply is not available in a pool.

1. Hold the queue with `wrq queue hold --reason 'job image cleanup'`.
   Wait for running jobs, image builds and maintenance to finish.
2. Stop other writers to the container engine, including external builds
   and pruning. If you cannot keep the engine idle, do not apply.
3. Repeat the preview, then run
   `wrq images clean-job-images --yes --engine-quiescent`.
4. Check the result before restarting other writers and releasing your hold.

## Pool cutover for prepared Compose tags

A runner must use the same tag layout when it checks an image and when it
starts the job. For upgrades or rollbacks that change the layout:

1. Run `wrq queue hold --reason 'prepared Compose tag cutover'` against the
   manager. Confirm the hold and wait for recovery to finish.
2. Request the [full job list](../reference/job-list-api.md) with
   `GET /api/v1/jobs?all=1` and no filters. Require HTTP 200, a JSON array
   and no `X-Wrq-Next-Before` header. No job may be running, stopping or
   frozen. Pending starts count as running. An empty drain
   report alone is insufficient. Stop if the list is incomplete, a runner is
   unreachable or a start has an unknown outcome.
3. Switch the affected runners under the hold. Verify each runner's version on
   that runner, not just at the manager.
4. Restart the manager after the last switch, even if its version is unchanged.
   This clears cached image checks. Verify the hold, recovery and full job list
   again before running `wrq queue release`.
