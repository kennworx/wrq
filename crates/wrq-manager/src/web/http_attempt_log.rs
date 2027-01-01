//! Selection of a verified attempt log before an HTTP window is read.
use crate::{
    historical_cache::HistoricalLog,
    historical_log::{HistoricalLog as AttemptLogState, RetentionPolicy},
    Job,
};
use std::{path::PathBuf, time::Duration};
use wrq_core::UnixMillis;

pub(crate) trait HistoricalLogSource: Send + Sync {
    fn historical(&self, job: &Job, attempt_number: u32) -> Result<HistoricalLog, AttemptLogState>;
    fn retention(&self, host: &str) -> Option<RetentionPolicy>;
    fn not_configured(&self) -> bool {
        false
    }
}

#[cfg(any(test, feature = "fixtures"))]
pub(crate) struct NoHistory;

#[cfg(any(test, feature = "fixtures"))]
impl HistoricalLogSource for NoHistory {
    fn not_configured(&self) -> bool {
        true
    }

    fn historical(
        &self,
        _job: &Job,
        _attempt_number: u32,
    ) -> Result<HistoricalLog, AttemptLogState> {
        Err(AttemptLogState::Unreachable)
    }

    fn retention(&self, _host: &str) -> Option<RetentionPolicy> {
        None
    }
}

pub(crate) struct LocalHistory {
    root: PathBuf,
    host: String,
    policy: RetentionPolicy,
}

impl LocalHistory {
    pub(crate) fn new(root: PathBuf, host: String, policy: RetentionPolicy) -> Self {
        Self { root, host, policy }
    }
}

impl HistoricalLogSource for LocalHistory {
    fn historical(&self, job: &Job, attempt_number: u32) -> Result<HistoricalLog, AttemptLogState> {
        if job.host.as_deref() != Some(&self.host) {
            return Err(AttemptLogState::Unreachable);
        }
        let number = u64::from(
            attempt_number
                .checked_sub(1)
                .ok_or(AttemptLogState::Missing)?,
        );
        if number != job.attempt_number
            && !job
                .attempts
                .iter()
                .any(|row| u64::from(row.attempt) == number)
        {
            return Err(AttemptLogState::Missing);
        }
        let id = job.attempt_id_at(number);
        match crate::runner_service::check_log(&self.root, &id)
            .map_err(|_error| AttemptLogState::Unreachable)?
        {
            crate::historical_cache::Remote::Kept => {
                let attempts = self.root.join("attempts");
                let attempt = wrq_runner::read_attempt_readonly(&attempts, &id)
                    .map_err(|_error| AttemptLogState::Missing)?
                    .ok_or(AttemptLogState::Missing)?;
                if attempt.id != id || attempt.host != self.host {
                    return Err(AttemptLogState::Missing);
                }
                Ok(HistoricalLog {
                    lease: None,
                    attempts_root: attempts,
                    attempt_id: id,
                    stale_as_of: None,
                })
            }
            crate::historical_cache::Remote::Expired => Err(AttemptLogState::Expired),
            crate::historical_cache::Remote::Missing => Err(AttemptLogState::Missing),
        }
    }

    fn retention(&self, host: &str) -> Option<RetentionPolicy> {
        (host == self.host).then(|| self.policy.clone())
    }
}

#[derive(Clone)]
pub(crate) struct RemoteHistory {
    root: PathBuf,
    runners: crate::runner_transport::Runners,
    snapshots: std::sync::Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
}

impl RemoteHistory {
    pub(crate) fn new(
        root: PathBuf,
        runners: crate::runner_transport::Runners,
        snapshots: std::sync::Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    ) -> Self {
        Self {
            root,
            runners,
            snapshots,
        }
    }
}

// The isolated cache never shares the manager's working ledger. Reserve space
// for one complete replacement plus metadata before fetching; an oversized reply is refused.
static HTTP_CACHE_LOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CacheLease;

impl Drop for CacheLease {
    fn drop(&mut self) {
        HTTP_CACHE_LOCK.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub(crate) fn try_cache_lock() -> Option<CacheLease> {
    HTTP_CACHE_LOCK
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::Acquire,
            std::sync::atomic::Ordering::Relaxed,
        )
        .ok()
        .map(|_| CacheLease)
}

const HTTP_CACHE_MAX_AGE: Duration = Duration::from_secs(604_800);
// Use a new directory so the service never reads or prunes the numeric-format cache.
pub(crate) const HTTP_CACHE_DIR: &str = "http-log-cache-v2";
const CACHED_AT: &str = "cached-at";

fn cache_stamp(path: &std::path::Path) -> Option<UnixMillis> {
    let stamp = path.join(CACHED_AT);
    (std::fs::metadata(&stamp).ok()?.len() == 24)
        .then(|| std::fs::read_to_string(stamp).ok())
        .flatten()
        .and_then(|text| UnixMillis::from_utc_text(&text))
}
pub(crate) fn cache_max_age(value: Option<&str>) -> anyhow::Result<Duration> {
    match value {
        None => Ok(HTTP_CACHE_MAX_AGE),
        Some(text) => wrq_core::duration_text::parse(text)
            .filter(|age| !age.is_zero())
            .ok_or_else(|| {
                anyhow::anyhow!("WRQ_HTTP_LOG_CACHE_MAX_AGE must be a positive duration such as 1d")
            }),
    }
}

pub(crate) fn configured_max_age() -> anyhow::Result<Duration> {
    anyhow::ensure!(std::env::var_os("WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS").is_none(),
        "WRQ_HTTP_LOG_CACHE_MAX_AGE_SECS is unsupported; set WRQ_HTTP_LOG_CACHE_MAX_AGE to a duration such as 1d");
    match std::env::var("WRQ_HTTP_LOG_CACHE_MAX_AGE") {
        Ok(value) => cache_max_age(Some(&value)),
        Err(std::env::VarError::NotPresent) => cache_max_age(None),
        Err(error) => Err(anyhow::anyhow!(
            "cannot read WRQ_HTTP_LOG_CACHE_MAX_AGE: {error}"
        )),
    }
}

pub(crate) fn maintain_state(
    root: &std::path::Path,
    state: &crate::State,
    now: UnixMillis,
    max_age: Duration,
) {
    let referenced: std::collections::HashSet<_> = state
        .jobs
        .values()
        .flat_map(|job| {
            std::iter::once(job.attempt_id()).chain(
                job.attempts
                    .iter()
                    .map(|end| job.attempt_id_at(u64::from(end.attempt))),
            )
        })
        .collect();
    if let Err(error) = maintain_http_cache(&root.join(HTTP_CACHE_DIR), now, max_age, &|id| {
        referenced.contains(id)
    }) {
        eprintln!("wrq: HTTP log cache maintenance: {error}");
    }
}

pub(crate) fn maintain_http_cache(
    root: &std::path::Path,
    now: UnixMillis,
    max_age: Duration,
    referenced: &impl Fn(&str) -> bool,
) -> std::io::Result<()> {
    let Some(_guard) = try_cache_lock() else {
        return Ok(());
    };
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let cached_at = cache_stamp(&path).unwrap_or_default();
        let exists = entry.file_name().to_str().is_some_and(referenced);
        if !exists || now.saturating_duration_since(cached_at) > max_age {
            if entry.file_type()?.is_dir() {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
    }
    Ok(())
}

const HTTP_CACHE_ENTRIES: usize = 32;
const HTTP_CACHE_BYTES: u64 = 512 * 1024 * 1024;
const HTTP_SNAPSHOT_BYTES: u64 = 128 * 1024 * 1024;
// Allow for two verification rows with 4096-byte host names, their journal and the age file.
const HTTP_METADATA_RESERVE: u64 = 128 * 1024;

fn directory_size(path: &std::path::Path) -> std::io::Result<u64> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    std::fs::read_dir(path)?.try_fold(0_u64, |sum, entry| {
        Ok(sum.saturating_add(directory_size(&entry?.path())?))
    })
}

pub(crate) fn prune_http_cache(
    root: &std::path::Path,
    max_entries: usize,
    max_bytes: u64,
) -> std::io::Result<()> {
    std::fs::create_dir_all(root)?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let path = entry?.path();
        let age = cache_stamp(&path).unwrap_or_default();
        entries.push((age, path.clone(), directory_size(&path)?));
    }
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut total = entries
        .iter()
        .fold(0_u64, |sum, entry| sum.saturating_add(entry.2));
    let mut count = entries.len();
    for (_, path, size) in entries {
        if count <= max_entries && total <= max_bytes {
            break;
        }
        if std::fs::symlink_metadata(&path)?.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        total = total.saturating_sub(size);
        count -= 1;
    }
    Ok(())
}

impl HistoricalLogSource for RemoteHistory {
    fn historical(&self, job: &Job, attempt_number: u32) -> Result<HistoricalLog, AttemptLogState> {
        let number = u64::from(
            attempt_number
                .checked_sub(1)
                .ok_or(AttemptLogState::Missing)?,
        );
        let id = job.attempt_id_at(number);
        crate::manager::valid_id(&id).map_err(|_error| AttemptLogState::Missing)?;
        if job.host.as_ref().is_some_and(|host| host.len() > 4096) {
            return Err(AttemptLogState::CacheUnavailable);
        }
        let guard = try_cache_lock().ok_or(AttemptLogState::CacheBusy)?;
        let cache = self.root.join(HTTP_CACHE_DIR);
        prune_http_cache(
            &cache,
            HTTP_CACHE_ENTRIES - 1,
            HTTP_CACHE_BYTES - HTTP_SNAPSHOT_BYTES - HTTP_METADATA_RESERVE,
        )
        .map_err(|_error| AttemptLogState::CacheUnavailable)?;
        let entry = cache.join(id);
        let now = crate::service::now_unix();
        let result = crate::historical_cache::historical_log_limited(
            &entry,
            &crate::historical_cache::TransportCheck(&self.runners, job.settled_lease_history()),
            now.as_millis(),
            job,
            number,
            HTTP_SNAPSHOT_BYTES,
        );
        if entry.is_dir() {
            let timestamp = now.to_utc_text().ok_or(AttemptLogState::CacheUnavailable)?;
            std::fs::write(entry.join(CACHED_AT), timestamp)
                .map_err(|_error| AttemptLogState::CacheUnavailable)?;
        }
        result.map(|mut snapshot| {
            snapshot.lease = Some(guard);
            snapshot
        })
    }
    fn retention(&self, host: &str) -> Option<RetentionPolicy> {
        self.snapshots.lock().ok()?.retention_policy(host)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AttemptLogAnswer {
    Window {
        attempts_root: PathBuf,
        attempt_id: String,
        stale_as_of: Option<u64>,
        lease: Option<CacheLease>,
    },
    Expired {
        retention_age_s: Option<u64>,
    },
    Unavailable {
        reason: &'static str,
    },
    HostUnreachable,
    CacheBusy,
    CacheUnavailable,
    UnknownAttempt,
}

pub(crate) fn answer(
    job: &Job,
    attempt_number: u32,
    historical: impl FnOnce(String) -> Result<HistoricalLog, AttemptLogState>,
    policy: Option<&RetentionPolicy>,
) -> AttemptLogAnswer {
    let Some(number) = attempt_number.checked_sub(1) else {
        return AttemptLogAnswer::UnknownAttempt;
    };
    let number = u64::from(number);
    if number > job.attempt_number
        || (number != job.attempt_number
            && !job
                .attempts
                .iter()
                .any(|row| u64::from(row.attempt) == number))
    {
        return AttemptLogAnswer::UnknownAttempt;
    }
    match historical(job.attempt_id_at(number)) {
        Ok(snapshot) => AttemptLogAnswer::Window {
            attempts_root: snapshot.attempts_root,
            attempt_id: snapshot.attempt_id,
            stale_as_of: snapshot.stale_as_of,
            lease: snapshot.lease,
        },
        Err(AttemptLogState::Expired) => AttemptLogAnswer::Expired {
            retention_age_s: policy.map(|p| p.retention_age_secs),
        },
        Err(AttemptLogState::Missing) => AttemptLogAnswer::Unavailable {
            reason: "missing or legacy",
        },
        Err(AttemptLogState::TooLarge) => AttemptLogAnswer::Unavailable {
            reason: "historical log exceeds the HTTP cache limit",
        },
        Err(AttemptLogState::CacheBusy) => AttemptLogAnswer::CacheBusy,
        Err(AttemptLogState::CacheUnavailable) => AttemptLogAnswer::CacheUnavailable,
        Err(AttemptLogState::Unreachable | AttemptLogState::Kept { .. }) => {
            AttemptLogAnswer::HostUnreachable
        }
    }
}
