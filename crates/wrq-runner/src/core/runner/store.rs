//! Durable attempt and log access.
//! Lazily opens the store and retains recovery and poll snapshots for each attempt.

#[cfg(test)]
use super::Path;
use super::{
    docker, fs, io, now, valid_id, Arc, Attempt, Error, IoContext, LogLine, PathBuf, Phase, Result,
    Runner, POLL_INVENTORY_AGE,
};

impl Runner {
    /// Use a transactional attempt and log store instead of the default SQLite database.
    #[must_use]
    pub fn with_store(self, store: Arc<dyn crate::attempt_db::AttemptStore>) -> Self {
        *self
            .attempt_stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(store);
        self
    }

    fn store(&self) -> Result<Arc<dyn crate::attempt_db::AttemptStore>> {
        let mut slot = self
            .attempt_stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(store) = slot.as_ref() {
            return Ok(Arc::clone(store));
        }
        let store: Arc<dyn crate::attempt_db::AttemptStore> =
            Arc::new(crate::attempt_db::SqliteAttemptDb::open(&self.root)?);
        *slot = Some(Arc::clone(&store));
        Ok(store)
    }

    /// Fast indexed check whether `id` is already recorded as ended and cleaned in the store.
    pub fn is_ended_and_cleaned(&self, id: &str) -> bool {
        self.store()
            .ok()
            .is_some_and(|store| store.is_ended_and_cleaned(id))
    }

    /// List all attempt IDs stored in the relational attempt store.
    pub fn list_attempt_ids(&self) -> Result<Vec<String>> {
        self.store()?.list_attempt_ids()
    }

    /// Whether `id` exists in the relational attempt store.
    pub fn has_attempt(&self, id: &str) -> Result<bool> {
        valid_id(id)?;
        self.store()?.attempt_exists(id)
    }

    pub(crate) fn delete_attempt_db(&self, id: &str) {
        if let Ok(store) = self.store() {
            let _ = store.delete_logs(id);
            let _ = store.delete_attempt(id);
        }
    }

    /// Persist an updated attempt and its retained logs together.
    pub fn save_attempt(&self, attempt: &Attempt) -> Result<()> {
        self.save(attempt)
    }

    /// Read one saved attempt and its logs from the same snapshot.
    pub fn attempt(&self, id: &str) -> Result<Attempt> {
        valid_id(id)?;
        let Some(mut attempt) = self.store()?.load_attempt_with_logs(id)? else {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::NotFound,
                format!("read attempt state {id}: not found in attempts.sqlite"),
            )));
        };
        check_identity(id, &attempt)?;
        attempt.usage.running_container_ids = None;
        Ok(attempt)
    }

    pub(crate) fn save(&self, attempt: &Attempt) -> Result<()> {
        self.store()?.save_attempt_with_logs(attempt, now())?;
        attempt.publish_log(&self.directory(&attempt.id));
        Ok(())
    }

    /// Bounded timestamped log records, ordered across stdout, stderr and services. A marker
    /// records omitted output when retention removed the middle of the log.
    pub fn logs(&self, id: &str) -> Result<Vec<LogLine>> {
        let attempt = self.attempt(id)?;
        Ok(crate::logs::with_marker(attempt.log, attempt.omitted))
    }

    /// Read retained output and newly omitted intervals after `after`. A deliberate expiration
    /// returns a notice, while unexpected missing/corrupt attempt files remain storage faults.
    pub fn log_page(&self, id: &str, after: u64) -> Result<crate::LogPage> {
        if after == crate::CHECK_LOG_RETENTION && crate::log_retained(&self.root, id)? {
            return Ok(crate::LogPage {
                cursor: after,
                lines: Vec::new(),
            });
        }
        valid_id(id)?;
        if self.expired_path(id).try_exists()? {
            let _ = self.recover_attempt(id)?;
            return Ok(crate::LogPage {
                cursor: after,
                lines: vec![LogLine {
                    sequence: 0,
                    newline: true,
                    timestamp_ms: 0,
                    service: "wrq".into(),
                    stream: crate::Stream::Marker,
                    text: format!("wrq: job {id} logs expired by host retention"),
                }],
            });
        }
        if let Ok(store) = self.store() {
            if let Ok(Some((meta, lines))) = store.read_logs_after(id, after) {
                return Ok(crate::logs::page_from_rows(meta, lines, after));
            }
        }
        let attempt = self.recover_attempt(id)?;
        Ok(crate::logs::page(&attempt, after))
    }

    /// Recover live attempt facts or the final facts retained by deliberate expiration. The
    /// latter exclude logs, but preserve an outcome not yet committed by the coordinator.
    pub fn recover_attempt(&self, id: &str) -> Result<Attempt> {
        valid_id(id)?;
        let expired = self.expired_path(id);
        if expired.try_exists().at("check expired attempt", &expired)? {
            let record = fs::read(&expired).at("read expired attempt", &expired)?;
            let attempt = crate::attempt_db::decode_attempt_record(&record)?;
            check_identity(id, &attempt)?;
            return Ok(attempt);
        }
        self.attempt(id)
    }

    /// Whether the attempt's end is recorded and its cleanup has not completed.
    #[must_use]
    pub fn cleaning_up(&self, id: &str) -> bool {
        self.cleaning_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(id)
    }

    /// Read the saved poll result with inventory verified by this runner process.
    pub fn poll_snapshot(&self, id: &str) -> Result<Attempt> {
        let mut attempt = self.recover_attempt(id)?;
        if let Ok(observed) = self.sampled.poll_inventory.lock() {
            attempt.usage.running_container_ids = observed
                .get(id)
                .filter(|entry| {
                    attempt.phase == Phase::Running
                        && entry.started == attempt.started_at()
                        && entry.observed.elapsed() <= POLL_INVENTORY_AGE
                })
                .map(|entry| entry.ids.clone());
        }
        Ok(attempt)
    }

    pub(crate) fn expired_path(&self, id: &str) -> PathBuf {
        self.root.join("expired").join(id)
    }

    /// Container ids currently bearing this runner's id and this job's and host's labels.
    pub fn resources(&self, id: &str) -> Result<Vec<String>> {
        valid_id(id)?;
        docker::owned_ids(
            &docker::Local,
            "container",
            &self.instance,
            &self.config.host,
            Some(id),
        )
    }
}

fn check_identity(id: &str, attempt: &Attempt) -> Result<()> {
    if attempt.id != id {
        return Err(Error::Invalid(format!(
            "read attempt state {id}: mismatched attempt id {}",
            attempt.id
        )));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn write_attempt_state(
    writer: impl io::Write,
    attempt: &Attempt,
    staging: &Path,
) -> Result<()> {
    use io::Write as _;

    // Frequent saves must not issue a file write for every JSON fragment.
    let mut writer = io::BufWriter::new(writer);
    serde_json::to_writer(&mut writer, attempt)?;
    writer.flush().at("flush attempt state", staging)?;
    Ok(())
}
