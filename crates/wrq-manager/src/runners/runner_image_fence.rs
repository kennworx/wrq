//! A unique reservation id is an epoch. Its tombstone rejects both late reserves and work.
use crate::{
    image_fence::Fence,
    runner_service::AttemptLocks,
    runner_transport::{RunnerReply, RunnerRequest, FENCED_CHECK},
};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use wrq_runner::{Build, Phase, Runner};

struct Entry {
    instance: String,
    attempt: String,
    live: bool,
    closed: bool,
    started: bool,
    build_pending: bool,
    cleared_at_ms: Option<u64>,
}

impl Entry {
    fn load(fence: &Fence, token: &str) -> Result<Option<Self>> {
        Ok(fence
            .db
            .query_row(
                "SELECT instance,attempt,live,closed,started,build_pending,cleared_at_ms
             FROM pool_reservation WHERE token=?1",
                [token],
                |row| {
                    Ok(Self {
                        instance: row.get(0)?,
                        attempt: row.get(1)?,
                        live: row.get(2)?,
                        closed: row.get(3)?,
                        started: row.get(4)?,
                        build_pending: row.get(5)?,
                        cleared_at_ms: row.get::<_, Option<i64>>(6)?.map(i64::cast_unsigned),
                    })
                },
            )
            .optional()?)
    }

    fn save(&self, fence: &Fence, token: &str) -> Result<()> {
        let written = fence.db.execute(
            "INSERT INTO pool_reservation(token,instance,attempt,live,closed,started,build_pending,cleared_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(token) DO UPDATE SET live=excluded.live,closed=excluded.closed,
                started=excluded.started,build_pending=excluded.build_pending,cleared_at_ms=excluded.cleared_at_ms
             WHERE instance=excluded.instance AND attempt=excluded.attempt
               AND closed<=excluded.closed AND started<=excluded.started AND build_pending<=excluded.build_pending
               AND (cleared_at_ms IS NULL OR cleared_at_ms=excluded.cleared_at_ms)",
            params![token, self.instance, self.attempt, self.live, self.closed, self.started, self.build_pending,
                self.cleared_at_ms.map(u64::cast_signed)],
        )?;
        ensure!(written == 1, "image reservation changed during operation");
        Ok(())
    }
}

pub(crate) const BIND: &str = "runner-images-bind";
pub(crate) const RESERVE_BOUND: &str = "runner-images-reserve-bound";
pub(crate) const RELEASE_KNOWN: &str = "runner-images-release-known";

pub(crate) fn control(verb: &str) -> bool {
    matches!(
        verb,
        "runner-images-reserve" | "runner-images-release" | BIND | RESERVE_BOUND | RELEASE_KNOWN
    )
}

pub(crate) fn enabled() -> bool {
    std::env::var_os("WRQ_IMAGE_FENCE_DIR").is_some()
}

pub(crate) fn with_reservation(
    runner: &Runner,
    locks: &AttemptLocks,
    request: &RunnerRequest,
    operation: impl FnOnce(
        &mut Vec<Build>,
        &mut dyn FnMut() -> std::io::Result<()>,
    ) -> Result<RunnerReply>,
) -> Result<RunnerReply> {
    let Some(token) = &request.image_reservation else {
        anyhow::bail!("missing image reservation");
    };
    crate::manager::valid_id(token)?;
    let fence = Fence::lock()?;
    let old = Entry::load(&fence, token)?;
    let existed = old.is_some();
    let mut entry = old.unwrap_or_else(|| Entry {
        instance: runner.instance().into(),
        attempt: request.id.clone(),
        live: false,
        closed: false,
        started: false,
        build_pending: false,
        cleared_at_ms: None,
    });
    ensure!(
        entry.instance == runner.instance() && entry.attempt == request.id,
        "image reservation identity mismatch"
    );
    if matches!(request.verb.as_str(), RESERVE_BOUND | RELEASE_KNOWN) {
        ensure!(existed, "known image reservation not found on this engine");
    }
    match request.verb.as_str() {
        BIND => (), // This creates an inert binding, not a live reservation.
        "runner-images-reserve" | RESERVE_BOUND => {
            ensure!(!entry.closed, "image reservation epoch closed");
            fence.check_batch()?;
            entry.live = true;
        }
        "runner-images-release" | RELEASE_KNOWN => {
            entry.closed = true;
            entry.save(&fence, token)?;
            drop(fence);
            settle(runner, locks, token, &entry)?;
            let fence = Fence::lock()?;
            entry.live = false;
            entry.save(&fence, token)?;
            builds(locks)?.remove(token);
            return Ok(RunnerReply {
                not_accepted: request.verb == RELEASE_KNOWN && !entry.started,
                ..RunnerReply::default()
            });
        }
        _ => {
            ensure!(
                existed && entry.live && !entry.closed,
                "image reservation is not live"
            );
            let prepares = request.verb == FENCED_CHECK && request.images.is_none();
            let previously_pending = entry.build_pending;
            entry.build_pending |= prepares;
            if prepares {
                entry.save(&fence, token)?;
            }
            drop(fence);
            let mut builds = Vec::new();
            let reply = operation(&mut builds, &mut || {
                let fence = Fence::lock().map_err(std::io::Error::other)?;
                entry.started = true;
                entry.save(&fence, token).map_err(std::io::Error::other)
            });
            if prepares {
                remember(locks, token, previously_pending, builds)?;
            }
            return reply;
        }
    }
    entry.save(&fence, token)?;
    Ok(RunnerReply::default())
}

// Called with the engine lock and exclusive runner maintenance access.
pub(crate) fn clear(fence: &Fence, id: &str, instance: Option<&str>) -> Result<()> {
    let token = id
        .strip_prefix("pool-")
        .context("expected a pool-* or build-work-* intake reservation")?;
    let mut entry =
        Entry::load(fence, token)?.context("no such pool intake reservation on this engine")?;
    ensure!(
        instance == Some(entry.instance.as_str()),
        "select the runner that owns this reservation"
    );
    ensure!(
        entry.live,
        "pool intake reservation is not held or already cleared"
    );
    wrq_runner::check_intake_quiescence()?;
    entry.closed = true;
    entry.live = false;
    entry.cleared_at_ms = Some(crate::service::now());
    entry.save(fence, token)
}

pub(crate) fn opaque_work(request: &RunnerRequest) -> bool {
    request.verb == "runner-image-check"
        || (request.verb == "runner-start"
            && request.job.as_ref().is_none_or(|job| job.tla.is_none()))
}

fn builds(
    locks: &AttemptLocks,
) -> Result<std::sync::MutexGuard<'_, std::collections::BTreeMap<String, Vec<Build>>>> {
    locks
        .fence_builds
        .lock()
        .map_err(|_| anyhow::anyhow!("image reservation builds lock poisoned"))
}

fn remember(locks: &AttemptLocks, token: &str, pending: bool, new: Vec<Build>) -> Result<()> {
    let mut builds = builds(locks)?;
    if !pending {
        builds.insert(token.into(), new);
    } else if let Some(previous) = builds.get_mut(token) {
        previous.extend(new);
    }
    Ok(())
}

fn settle(runner: &Runner, locks: &AttemptLocks, token: &str, entry: &Entry) -> Result<()> {
    if !entry.live {
        return Ok(());
    }
    if entry.started {
        let attempt = runner
            .recover_attempt(&entry.attempt)
            .context("no final attempt recorded for image reservation")?;
        ensure!(
            attempt.phase == Phase::Ended
                && attempt.cleaned
                && runner.resources(&entry.attempt)?.is_empty(),
            "image reservation attempt has not settled"
        );
    }
    if entry.build_pending {
        // A missing registry entry (including after restart) is not evidence of completion.
        // A failed Docker client may have disconnected before the engine stopped.
        ensure!(
            builds(locks)?
                .get(token)
                .is_some_and(|builds| builds.iter().all(Build::settlement_confirmed)),
            "image reservation has unconfirmed builds"
        );
    }
    Ok(())
}
