//! Hourly host block-device write readings, and durable UTC-day totals.
use crate::runner::{Error, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::{collections::VecDeque, io::Write, path::Path};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const MAX_BOUNDARY_SKEW: u64 = 45 * 60;

/// Complete observed writes over a sample-aligned interval of about 24 hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceWriteWindow {
    /// Sum of observed deltas; a counter reset contributes no delta.
    pub bytes_written: u64,
    /// Actual interval between the boundary samples, in seconds.
    pub window_secs: u64,
    /// This is an approximately 24-hour, not exact wall-clock, interval.
    pub approximate: bool,
}

/// One host device's sampled writes. Timestamps are Unix seconds; counters are bytes.
pub(crate) struct DeviceWrites {
    db: Connection,
    device: String,
    last: Option<(u64, u64, u64, u64)>, // day, total, counter, time
    samples: VecDeque<(u64, u64)>,      // time, delta
    attempted: Option<u64>,
    warned: bool,
}

impl DeviceWrites {
    pub(crate) fn open(root: &Path, device: &str) -> Result<Self> {
        if device.is_empty()
            || !device
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(Error::Invalid("invalid block device name".into()));
        }
        let db = Connection::open(root.join("device_writes.sqlite"))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS device_writes (device TEXT NOT NULL, day INTEGER NOT NULL, bytes_written_that_day INTEGER NOT NULL, last_counter INTEGER NOT NULL, sampled_at INTEGER NOT NULL, PRIMARY KEY(device, day));")?;
        let last: Option<(i64, i64, i64, i64)> = db.query_row(
            "SELECT day, bytes_written_that_day, last_counter, sampled_at FROM device_writes WHERE device = ?1 ORDER BY day DESC LIMIT 1",
            [device], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        ).optional()?;
        let nonnegative = |n| {
            u64::try_from(n).map_err(|_error| Error::Invalid("negative device write record".into()))
        };
        let last = last
            .map(|(day, total, counter, time)| {
                Ok::<_, Error>((
                    nonnegative(day)?,
                    nonnegative(total)?,
                    nonnegative(counter)?,
                    nonnegative(time)?,
                ))
            })
            .transpose()?;
        Ok(Self {
            db,
            device: device.into(),
            last,
            samples: VecDeque::new(),
            attempted: None,
            warned: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn disable_sync_for_window_test(&self) {
        self.db.pragma_update(None, "synchronous", "OFF").unwrap();
    }

    /// At most one attempt per hour. Failed readings leave the durable baseline untouched.
    pub(crate) fn sample(
        &mut self,
        now: u64,
        read: impl FnOnce(&str) -> std::io::Result<String>,
        log: &mut impl Write,
    ) -> Result<()> {
        let since = self.attempted.or(self.last.map(|last| last.3));
        if since.is_some_and(|since| now.saturating_sub(since) < HOUR) {
            return Ok(());
        }
        self.attempted = Some(now);
        let value = read(&self.device)
            .ok()
            .and_then(|text| crate::disk::parse_block_stat(&text));
        let Some(counter) = value else {
            if !self.warned {
                let _logged = writeln!(
                    log,
                    "wrq: cannot read block write counter for {}",
                    self.device
                );
                self.warned = true;
            }
            return Ok(());
        };
        let day = now / DAY;
        let delta = self.last.map_or(0, |last| counter.saturating_sub(last.2));
        let prior = self
            .last
            .filter(|last| last.0 == day)
            .map_or(0, |last| last.1);
        let total = prior.saturating_add(delta);
        let integer = |n| {
            i64::try_from(n).map_err(|_error| {
                Error::Invalid("device write counter exceeds SQLite integer range".into())
            })
        };
        self.db.execute("INSERT INTO device_writes (device, day, bytes_written_that_day, last_counter, sampled_at) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(device, day) DO UPDATE SET bytes_written_that_day=excluded.bytes_written_that_day, last_counter=excluded.last_counter, sampled_at=excluded.sampled_at", params![self.device, integer(day)?, integer(total)?, integer(counter)?, integer(now)?])?;
        self.last = Some((day, total, counter, now));
        self.samples.push_back((now, delta));
        if self.samples.len() > 48 {
            self.samples.pop_front();
        }
        self.warned = false;
        Ok(())
    }

    pub(crate) fn written_today(&self, now: u64) -> Option<u64> {
        self.last
            .filter(|last| last.0 == now / DAY && now >= last.3 && now - last.3 < 2 * HOUR)
            .map(|last| last.1)
    }

    pub(crate) fn written_last_24h(&self, now: u64) -> Option<DeviceWriteWindow> {
        let end = self.samples.back()?.0;
        if end > now || now - end >= 2 * HOUR {
            return None;
        }
        let target = end.checked_sub(DAY)?;
        let (index, &(start, _)) = self
            .samples
            .iter()
            .enumerate()
            .min_by_key(|(_, (time, _))| time.abs_diff(target))?;
        if start.abs_diff(target) > MAX_BOUNDARY_SKEW {
            return None;
        }
        if start > target && index > 0 && start - self.samples.get(index - 1)?.0 >= 2 * HOUR {
            return None;
        }
        let mut previous = start;
        let mut total = 0_u64;
        for &(time, delta) in self.samples.iter().skip(index + 1) {
            if time.saturating_sub(previous) >= 2 * HOUR {
                return None;
            }
            total = total.saturating_add(delta);
            previous = time;
        }
        Some(DeviceWriteWindow {
            bytes_written: total,
            window_secs: end - start,
            approximate: true,
        })
    }
}

impl crate::Runner {
    pub(crate) fn sample_device_writes(&self) {
        self.sample_device_writes_with(
            crate::runner::now() / 1000,
            |device| std::fs::read_to_string(Path::new("/sys/block").join(device).join("stat")),
            &mut std::io::stderr(),
        );
    }

    pub(crate) fn sample_device_writes_with(
        &self,
        now: u64,
        read: impl FnOnce(&str) -> std::io::Result<String>,
        log: &mut impl Write,
    ) {
        if let Some(writes) = &self.device_writes {
            let mut writes = writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(error) = writes.sample(now, read, log) {
                if !writes.warned {
                    let _logged = writeln!(log, "wrq: device write sampling: {error}");
                    writes.warned = true;
                }
            }
        }
    }

    /// The configured device's latest measurements; none when sampling is not configured.
    #[must_use]
    pub fn disk_write_reading(&self) -> Option<wrq_core::DiskWriteReading> {
        let device = self.config.disk_device.clone()?;
        let now = crate::runner::now() / 1000;
        let writes = self.device_writes.as_ref().map(|writes| {
            writes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let window = writes
            .as_ref()
            .and_then(|writes| writes.written_last_24h(now));
        let sampled_at_ms = writes
            .as_ref()
            .and_then(|writes| writes.last.map(|last| last.3.saturating_mul(1000)));
        Some(wrq_core::DiskWriteReading {
            device,
            sampled_at_ms,
            written_today_bytes: writes.as_ref().and_then(|writes| writes.written_today(now)),
            written_24h_bytes: window.map(|w| w.bytes_written),
            window_secs: window.map(|w| w.window_secs),
            approximate: window.map(|w| w.approximate),
        })
    }

    /// Known bytes written on the configured device since the UTC day began.
    #[must_use]
    pub fn written_today(&self) -> Option<u64> {
        self.device_writes
            .as_ref()?
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .written_today(crate::runner::now() / 1000)
    }

    /// Complete observed writes in about 24 hours ending at the latest sample, with the actual
    /// span (23h15m–24h45m). Returns none for gaps of two hours or stale readings.
    #[must_use]
    pub fn written_last_24h(&self) -> Option<DeviceWriteWindow> {
        self.device_writes
            .as_ref()?
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .written_last_24h(crate::runner::now() / 1000)
    }
}
