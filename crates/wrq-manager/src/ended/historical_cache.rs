//! Cache verification times and retention state separately from historical log rows.
//! A failed probe never overwrites the last successfully verified snapshot.
use crate::historical_log::HistoricalLog as AttemptLogState;
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Remote {
    Kept,
    Expired,
    Missing,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unreachable;

pub(crate) trait RunnerCheck {
    fn check(&self, host: &str, attempt_id: &str) -> Result<Remote, Unreachable>;
    fn fetch(&self, _host: &str, _attempt_id: &str) -> Result<wrq_runner::Attempt, Unreachable> {
        Err(Unreachable)
    }
}

pub(crate) struct TransportCheck<'a>(
    pub(crate) &'a crate::runner_transport::Runners,
    pub(crate) bool,
);

impl RunnerCheck for TransportCheck<'_> {
    fn check(&self, host: &str, id: &str) -> Result<Remote, Unreachable> {
        let reply = self
            .0
            .get(host)
            .ok_or(Unreachable)?
            .call(&crate::runner_transport::RunnerRequest::new(
                "runner-log-check",
                id,
            ))
            .map_err(|_error| Unreachable)?;
        if reply.host.as_deref() != Some(host) {
            return Err(Unreachable);
        }
        reply.log_state.ok_or(Unreachable)
    }

    fn fetch(&self, host: &str, id: &str) -> Result<wrq_runner::Attempt, Unreachable> {
        let mut request = crate::runner_transport::RunnerRequest::new("runner-recover", id);
        request.settled_history = self.1;
        let reply = self
            .0
            .get(host)
            .ok_or(Unreachable)?
            .call(&request)
            .map_err(|_error| Unreachable)?;
        if reply.host.as_deref() != Some(host) {
            return Err(Unreachable);
        }
        let attempt = reply.attempt.ok_or(Unreachable)?;
        if attempt.host != host || attempt.id != id || reply.expired {
            return Err(Unreachable);
        }
        Ok(attempt)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CacheMeta {
    pub(crate) verified_at_ms: u64,
    pub(crate) host: String,
    pub(crate) state: AttemptLogState,
}

pub(crate) fn write_meta(dir: &Path, id: &str, meta: &CacheMeta) -> anyhow::Result<()> {
    fs::create_dir_all(dir)?;
    let db = Connection::open(dir.join("history.sqlite"))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS verification(
            id TEXT PRIMARY KEY, verified_at_ms INTEGER NOT NULL, host TEXT NOT NULL,
            omitted INTEGER CHECK(omitted IN (0,1))
        ) STRICT;",
    )?;
    let omitted = match meta.state {
        AttemptLogState::Kept { omitted } => Some(omitted),
        AttemptLogState::Unreachable => None,
        _ => return remove_meta(dir, id),
    };
    db.execute(
        "INSERT OR REPLACE INTO verification(id,verified_at_ms,host,omitted) VALUES (?1,?2,?3,?4)",
        params![id, meta.verified_at_ms.cast_signed(), meta.host, omitted],
    )?;
    Ok(())
}

pub(crate) fn read_meta(dir: &Path, id: &str) -> Option<CacheMeta> {
    let db =
        Connection::open_with_flags(dir.join("history.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()?;
    db.query_row(
        "SELECT verified_at_ms,host,omitted FROM verification WHERE id=?1",
        [id],
        |row| {
            Ok(CacheMeta {
                verified_at_ms: row.get::<_, i64>(0)?.cast_unsigned(),
                host: row.get(1)?,
                state: row
                    .get::<_, Option<bool>>(2)?
                    .map_or(AttemptLogState::Unreachable, |omitted| {
                        AttemptLogState::Kept { omitted }
                    }),
            })
        },
    )
    .ok()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HistoricalLog {
    pub(crate) lease: Option<crate::http_attempt_log::CacheLease>,
    pub(crate) attempts_root: std::path::PathBuf,
    pub(crate) attempt_id: String,
    pub(crate) stale_as_of: Option<u64>,
}

fn remove_meta(dir: &Path, id: &str) -> anyhow::Result<()> {
    let path = dir.join("history.sqlite");
    if path.try_exists()? {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.execute("DELETE FROM verification WHERE id=?1", [id])?;
    }
    Ok(())
}

fn attempt_lock(dir: &Path, id: &str) -> &'static std::sync::Mutex<()> {
    use std::hash::{Hash, Hasher};
    static LOCKS: std::sync::OnceLock<[std::sync::Mutex<()>; 64]> = std::sync::OnceLock::new();
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    dir.hash(&mut hash);
    id.hash(&mut hash);
    let index = usize::try_from(hash.finish() % 64).expect("stripe index fits usize");
    LOCKS
        .get_or_init(|| std::array::from_fn(|_| std::sync::Mutex::new(())))
        .get(index)
        .expect("stripe index is bounded")
}

fn invalidate(dir: &Path, id: &str) -> Result<(), AttemptLogState> {
    wrq_runner::delete_attempt_from_db(&dir.join("attempts"), id)
        .map_err(|_error| AttemptLogState::Unreachable)?;
    remove_meta(&dir.join("attempts"), id).map_err(|_error| AttemptLogState::Unreachable)
}

fn offline_result(dir: &Path, id: &str, host: &str) -> Result<HistoricalLog, AttemptLogState> {
    let attempts = dir.join("attempts");
    let meta = read_meta(&attempts, id)
        .filter(|meta| meta.host == host && matches!(meta.state, AttemptLogState::Kept { .. }))
        .filter(|_| wrq_runner::attempt_version_readonly(&attempts, id).is_some())
        .ok_or(AttemptLogState::Unreachable)?;
    Ok(HistoricalLog {
        lease: None,
        attempts_root: attempts,
        attempt_id: id.to_owned(),
        stale_as_of: Some(meta.verified_at_ms),
    })
}

fn fetch_snapshot(
    dir: &Path,
    check: &impl RunnerCheck,
    host: &str,
    id: &str,
    now: u64,
) -> Result<wrq_runner::Attempt, AttemptLogState> {
    let attempt = check
        .fetch(host, id)
        .map_err(|_error| match check.check(host, id) {
            result @ Ok(Remote::Expired | Remote::Missing) => {
                if invalidate(dir, id).is_err() {
                    AttemptLogState::Unreachable
                } else if matches!(result, Ok(Remote::Expired)) {
                    AttemptLogState::Expired
                } else {
                    AttemptLogState::Missing
                }
            }
            Ok(Remote::Kept) | Err(_) => {
                let _recorded = write_meta(
                    &dir.join("attempts"),
                    &format!("{id}.offline"),
                    &CacheMeta {
                        verified_at_ms: now,
                        host: host.into(),
                        state: AttemptLogState::Unreachable,
                    },
                );
                AttemptLogState::Unreachable
            }
        })?;
    if attempt.id != id || attempt.host != host {
        return Err(AttemptLogState::Unreachable);
    }
    Ok(attempt)
}

#[cfg(test)]
pub(crate) fn historical_log(
    dir: &Path,
    check: &impl RunnerCheck,
    now: u64,
    job: &crate::Job,
    number: u64,
) -> Result<HistoricalLog, AttemptLogState> {
    historical_log_limited(dir, check, now, job, number, u64::MAX)
}

pub(crate) fn historical_log_limited(
    dir: &Path,
    check: &impl RunnerCheck,
    now: u64,
    job: &crate::Job,
    number: u64,
    max_snapshot_bytes: u64,
) -> Result<HistoricalLog, AttemptLogState> {
    if number != job.attempt_number
        && !job
            .attempts
            .iter()
            .any(|end| u64::from(end.attempt) == number)
    {
        return Err(AttemptLogState::Missing);
    }
    let id = job.attempt_id_at(number);
    let _guard = attempt_lock(dir, &id)
        .lock()
        .map_err(|_poison| AttemptLogState::Unreachable)?;
    let host = job.host.as_deref().ok_or(AttemptLogState::Unreachable)?;
    let attempts = dir.join("attempts");
    if let Some(meta) = read_meta(&attempts, &id).filter(|meta| {
        meta.host == host
            && matches!(meta.state, AttemptLogState::Kept { .. })
            && now >= meta.verified_at_ms
            && now - meta.verified_at_ms < 60_000
            && wrq_runner::attempt_version_readonly(&attempts, &id).is_some()
    }) {
        return Ok(HistoricalLog {
            lease: None,
            attempts_root: attempts,
            attempt_id: id,
            stale_as_of: Some(meta.verified_at_ms),
        });
    }
    let offline_id = format!("{id}.offline");
    if read_meta(&attempts, &offline_id).is_some_and(|meta| {
        meta.host == host && now >= meta.verified_at_ms && now - meta.verified_at_ms < 60_000
    }) {
        return offline_result(dir, &id, host);
    }
    let check_result = check.check(host, &id);
    if check_result.is_ok() {
        remove_meta(&attempts, &offline_id).map_err(|_error| AttemptLogState::Unreachable)?;
    }
    match check_result {
        Ok(Remote::Kept) => (),
        Ok(Remote::Expired | Remote::Missing) => {
            let state = if matches!(check_result, Ok(Remote::Expired)) {
                AttemptLogState::Expired
            } else {
                AttemptLogState::Missing
            };
            invalidate(dir, &id)?;
            return Err(state);
        }
        Err(_) => {
            write_meta(
                &attempts,
                &offline_id,
                &CacheMeta {
                    verified_at_ms: now,
                    host: host.into(),
                    state: AttemptLogState::Unreachable,
                },
            )
            .map_err(|_error| AttemptLogState::Unreachable)?;
            return offline_result(dir, &id, host);
        }
    }
    let attempt = match fetch_snapshot(dir, check, host, &id, now) {
        Ok(attempt) => attempt,
        Err(AttemptLogState::Unreachable) => return offline_result(dir, &id, host),
        Err(state) => return Err(state),
    };
    let size = serde_json::to_vec(&attempt)
        .map_err(|_error| AttemptLogState::Unreachable)?
        .len();
    if u64::try_from(size).unwrap_or(u64::MAX) > max_snapshot_bytes {
        return Err(AttemptLogState::TooLarge);
    }
    crate::pool_service::cache(dir, &attempt, false).map_err(|_error| AttemptLogState::Missing)?;
    let state = crate::historical_log::classify(dir, job, number, true)
        .map_err(|_error| AttemptLogState::Missing)?;
    write_meta(
        &attempts,
        &id,
        &CacheMeta {
            verified_at_ms: now,
            host: host.into(),
            state,
        },
    )
    .map_err(|_error| AttemptLogState::Missing)?;
    Ok(HistoricalLog {
        lease: None,
        attempts_root: attempts,
        attempt_id: id,
        stale_as_of: None,
    })
}
