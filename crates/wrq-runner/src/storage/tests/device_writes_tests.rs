use crate::device_writes::{DeviceTime, DeviceWrites};
use wrq_core::UnixMillis;

const HOUR: u64 = 3600;

fn secs(value: u64) -> DeviceTime {
    DeviceTime::from_secs(value)
}

fn line(bytes: u64) -> String {
    format!("0 0 0 0 0 0 {} 0 0 0 0", bytes / 512)
}

fn window(bytes_written: u64, window_secs: u64) -> crate::DeviceWriteWindow {
    crate::DeviceWriteWindow {
        bytes_written,
        window: std::time::Duration::from_secs(window_secs),
        approximate: true,
    }
}

#[test]
fn no_device_disables_the_sampler() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    runner.sample_device_writes();
    assert_eq!(runner.written_today(), None);
    assert_eq!(runner.written_last_24h(), None);
    assert!(!root.path().join("device_writes.sqlite").exists());
}

#[test]
fn device_write_sqlite_stores_unix_days_and_seconds_and_reads_them_after_reopen() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "sda").unwrap();
    let start = 24 * HOUR;
    writes
        .sample(secs(start), |_| Ok(line(512)), &mut Vec::new())
        .unwrap();
    let db = rusqlite::Connection::open(root.path().join("device_writes.sqlite")).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 0);
    let row = || {
        db.query_row("SELECT day, sampled_at FROM device_writes", [], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })
        .unwrap()
    };
    assert_eq!(row(), (1, 86_400));
    drop(writes);
    let mut writes = DeviceWrites::open(root.path(), "sda").unwrap();
    assert_eq!(writes.written_today(secs(start - 1)), None);
    assert_eq!(writes.written_today(secs(start)), Some(0));
    writes
        .sample(
            secs(start + HOUR - 1),
            |_| panic!("not yet due"),
            &mut Vec::new(),
        )
        .unwrap();
    writes
        .sample(secs(start + HOUR), |_| Ok(line(1024)), &mut Vec::new())
        .unwrap();
    assert_eq!(row(), (1, 90_000));
    assert_eq!(writes.written_today(secs(start + HOUR)), Some(512));

    db.execute("UPDATE device_writes SET sampled_at=-1", [])
        .unwrap();
    assert!(DeviceWrites::open(root.path(), "sda").is_err());
}

#[test]
fn device_write_sqlite_rejects_an_unrepresentable_timestamp() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "sda").unwrap();
    let error = writes
        .sample(secs(u64::MAX), |_| Ok(line(512)), &mut Vec::new())
        .unwrap_err();
    assert!(error.to_string().contains("exceeds SQLite integer range"));
}

#[test]
fn configured_runner_publishes_device_reading() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::RunnerConfig {
        disk_device: Some("nvme0n1".into()),
        ..Default::default()
    };
    let runner = crate::Runner::open(root.path().into(), config).unwrap();
    let now = crate::clock::now_unix();
    runner.sample_device_writes_with(
        DeviceTime::from_unix(now),
        |_| Ok(line(100 * 512)),
        &mut Vec::new(),
    );
    let reading = runner.disk_write_reading().unwrap();
    assert_eq!(reading.device, "nvme0n1");
    assert_eq!(
        reading.sampled_at,
        Some(UnixMillis::from_millis(now.as_millis() / 1000 * 1000))
    );
    assert_eq!(reading.written_today_bytes, Some(0));
    assert_eq!(reading.written_24h_bytes, None);
}

#[test]
fn configured_runner_with_a_missing_device_leaves_totals_unknown() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::RunnerConfig {
        disk_device: Some("wrq_missing_device_751".into()),
        ..Default::default()
    };
    let runner = crate::Runner::open(root.path().into(), config).unwrap();
    runner.sample_device_writes();
    assert_eq!(runner.written_today(), None);
    assert_eq!(runner.written_last_24h(), None);
    assert!(root.path().join("device_writes.sqlite").exists());
}

#[test]
fn unavailable_device_write_database_does_not_prevent_runner_open() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("device_writes.sqlite")).unwrap();
    let config = crate::RunnerConfig {
        disk_device: Some("nvme0n1".into()),
        ..Default::default()
    };
    let runner = crate::Runner::open(root.path().into(), config).unwrap();
    assert_eq!(runner.written_today(), None);
}

#[test]
fn hourly_deltas_roll_over_reset_and_survive_restart() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    let mut log = Vec::new();
    let sample = |writes: &mut DeviceWrites, now, value| {
        writes
            .sample(secs(now), |_| Ok(line(value)), &mut Vec::new())
            .unwrap();
    };
    sample(&mut writes, 22 * HOUR, 100 * 512);
    sample(&mut writes, 23 * HOUR, 150 * 512);
    assert_eq!(writes.written_today(secs(23 * HOUR)), Some(50 * 512));
    drop(writes);
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    assert_eq!(writes.written_today(secs(23 * HOUR)), Some(50 * 512));
    sample(&mut writes, 24 * HOUR, 170 * 512);
    assert_eq!(writes.written_today(secs(24 * HOUR)), Some(20 * 512));
    sample(&mut writes, 25 * HOUR, 10 * 512);
    assert_eq!(writes.written_today(secs(25 * HOUR)), Some(20 * 512));
    sample(&mut writes, 26 * HOUR, 15 * 512);
    assert_eq!(writes.written_today(secs(26 * HOUR)), Some(25 * 512));
    writes
        .sample(secs(26 * HOUR + 1), |_| panic!("not yet due"), &mut log)
        .unwrap();
    assert!(log.is_empty());
}

#[test]
fn last_24_hours_needs_a_full_in_memory_window_and_keeps_only_48_samples() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    // Restart durability is checked separately; avoid 51 real syncs in the window test.
    writes.disable_sync_for_window_test();
    for hour in 0..=50 {
        writes
            .sample(secs(hour * HOUR), |_| Ok(line(hour * 512)), &mut Vec::new())
            .unwrap();
        if hour == 23 {
            assert_eq!(writes.written_last_24h(secs(hour * HOUR)), None);
        }
        if hour == 24 {
            assert_eq!(
                writes.written_last_24h(secs(hour * HOUR)),
                Some(window(24 * 512, 24 * HOUR))
            );
        }
    }
    assert_eq!(
        writes.written_last_24h(secs(50 * HOUR)),
        Some(window(24 * 512, 24 * HOUR))
    );
    assert_eq!(writes.written_last_24h(secs(53 * HOUR)), None);
    drop(writes);
    let writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    assert_eq!(writes.written_last_24h(secs(50 * HOUR)), None);
    assert_eq!(writes.written_today(secs(50 * HOUR)), Some(3 * 512));
}

#[test]
fn last_24_hours_accepts_cumulative_scheduler_jitter() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    writes.disable_sync_for_window_test();
    for hour in 0..=25 {
        writes
            .sample(
                secs(hour * (HOUR + 90)),
                |_| Ok(line(hour * 512)),
                &mut Vec::new(),
            )
            .unwrap();
    }
    let end = 25 * (HOUR + 90);
    let window = writes.written_last_24h(secs(end)).unwrap();
    assert_eq!(window.bytes_written, 23 * 512);
    assert_eq!(window.window.as_secs(), 23 * (HOUR + 90));
    assert!(window.approximate);
    assert_eq!(writes.written_last_24h(secs(end + 2 * HOUR)), None);
    let mut writes = DeviceWrites::open(root.path(), "nvme1n1").unwrap();
    writes.disable_sync_for_window_test();
    for hour in 0..=25 {
        writes
            .sample(
                secs(hour * (HOUR + 60)),
                |_| Ok(line(hour * 512)),
                &mut Vec::new(),
            )
            .unwrap();
    }
    let end = 25 * (HOUR + 60);
    let window = writes.written_last_24h(secs(end)).unwrap();
    assert_eq!(window.bytes_written, 24 * 512);
    assert_eq!(window.window.as_secs(), 24 * (HOUR + 60));
    assert!(window.approximate);
}

#[test]
fn last_24_hours_rejects_a_gap_crossing_the_boundary() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    writes.disable_sync_for_window_test();
    writes
        .sample(secs(0), |_| Ok(line(0)), &mut Vec::new())
        .unwrap();
    for hour in 1..23 {
        writes
            .sample(
                secs(hour * HOUR),
                |_| Err(std::io::Error::other("unreadable")),
                &mut Vec::new(),
            )
            .unwrap();
    }
    for hour in 23..=46 {
        writes
            .sample(secs(hour * HOUR), |_| Ok(line(hour * 512)), &mut Vec::new())
            .unwrap();
    }
    assert_eq!(writes.written_last_24h(secs(46 * HOUR)), None);
    writes
        .sample(secs(47 * HOUR), |_| Ok(line(47 * 512)), &mut Vec::new())
        .unwrap();
    assert_eq!(
        writes.written_last_24h(secs(47 * HOUR)),
        Some(window(24 * 512, 24 * HOUR))
    );
    assert_eq!(
        writes.written_last_24h(secs(47 * HOUR + 1)),
        Some(window(24 * 512, 24 * HOUR))
    );
}

#[test]
fn last_24_hours_rejects_outage_before_nearest_boundary() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    writes.disable_sync_for_window_test();
    writes
        .sample(secs(0), |_| Ok(line(0)), &mut Vec::new())
        .unwrap();
    for hour in 23..=45 {
        writes
            .sample(secs(hour * HOUR), |_| Ok(line(hour * 512)), &mut Vec::new())
            .unwrap();
    }
    let end = 46 * HOUR + 1800;
    writes
        .sample(secs(end), |_| Ok(line(46 * 512)), &mut Vec::new())
        .unwrap();
    assert_eq!(writes.written_last_24h(secs(end)), None);
}

#[test]
fn last_24_hours_reports_actual_span_for_a_boundary_straddling_delta() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    writes.disable_sync_for_window_test();
    writes
        .sample(secs(0), |_| Ok(line(0)), &mut Vec::new())
        .unwrap();
    for hour in 1..=24 {
        writes
            .sample(
                secs(hour * HOUR + 1),
                |_| Ok(line(hour * 512)),
                &mut Vec::new(),
            )
            .unwrap();
    }
    assert_eq!(
        writes.written_last_24h(secs(24 * HOUR + 1)),
        Some(window(24 * 512, 24 * HOUR + 1))
    );
}

#[test]
fn last_24_hours_rejects_a_missing_hour_inside_the_window() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    writes.disable_sync_for_window_test();
    for hour in 0..=24 {
        if hour == 12 {
            writes
                .sample(
                    secs(hour * HOUR),
                    |_| Err(std::io::Error::other("unreadable")),
                    &mut Vec::new(),
                )
                .unwrap();
        } else {
            writes
                .sample(secs(hour * HOUR), |_| Ok(line(hour * 512)), &mut Vec::new())
                .unwrap();
        }
    }
    assert_eq!(writes.written_last_24h(secs(24 * HOUR)), None);
}

#[test]
fn database_failure_does_not_abort_runner_maintenance_sampling() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = crate::RunnerConfig {
        disk_device: Some("nvme0n1".into()),
        ..Default::default()
    };
    let runner = crate::Runner::open(root.path().into(), config).unwrap();
    let db = rusqlite::Connection::open(root.path().join("device_writes.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_write BEFORE INSERT ON device_writes BEGIN SELECT RAISE(FAIL, 'injected'); END;").unwrap();
    let mut log = Vec::new();
    runner
        .maintain_with(|| runner.sample_device_writes_with(secs(HOUR), |_| Ok(line(512)), &mut log))
        .unwrap();
    assert!(String::from_utf8(log.clone())
        .unwrap()
        .contains("device write"));
    runner.sample_device_writes_with(secs(2 * HOUR), |_| Ok(line(512)), &mut log);
    assert_eq!(String::from_utf8(log.clone()).unwrap().lines().count(), 1);
    assert_eq!(runner.written_today(), None);
    db.execute_batch("DROP TRIGGER refuse_write;").unwrap();
    runner.sample_device_writes_with(secs(3 * HOUR), |_| Ok(line(1024)), &mut log);
    let count: i64 = db
        .query_row("SELECT count(*) FROM device_writes", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn today_becomes_unknown_when_the_latest_reading_is_stale() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut writes = DeviceWrites::open(root.path(), "nvme0n1").unwrap();
    writes
        .sample(secs(HOUR), |_| Ok(line(512)), &mut Vec::new())
        .unwrap();
    assert_eq!(writes.written_today(secs(3 * HOUR - 1)), Some(0));
    writes
        .sample(
            secs(2 * HOUR),
            |_| Err(std::io::Error::other("unreadable")),
            &mut Vec::new(),
        )
        .unwrap();
    assert_eq!(writes.written_today(secs(3 * HOUR)), None);
    writes
        .sample(secs(3 * HOUR), |_| Ok(line(1024)), &mut Vec::new())
        .unwrap();
    assert_eq!(writes.written_today(secs(3 * HOUR)), Some(512));
}

#[test]
fn unreadable_counter_is_not_recorded_and_logs_once_until_recovery() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(DeviceWrites::open(root.path(), "../sda").is_err());
    let mut writes = DeviceWrites::open(root.path(), "missing").unwrap();
    let mut log = Vec::new();
    for hour in [1, 2] {
        writes
            .sample(
                secs(hour * HOUR),
                |_| Err(std::io::Error::other("unreadable")),
                &mut log,
            )
            .unwrap();
    }
    assert_eq!(String::from_utf8(log.clone()).unwrap().lines().count(), 1);
    assert_eq!(writes.written_today(secs(2 * HOUR)), None);
    writes
        .sample(secs(3 * HOUR), |_| Ok(line(512)), &mut log)
        .unwrap();
    assert_eq!(writes.written_today(secs(3 * HOUR)), Some(0));
    writes
        .sample(secs(4 * HOUR), |_| Ok("invalid".into()), &mut log)
        .unwrap();
    assert_eq!(String::from_utf8(log).unwrap().lines().count(), 2);
}
