use super::*;

#[test]
fn build_feed_acknowledges_expiration_from_either_cursor_range() {
    let root = tempfile::tempdir().unwrap();
    let fixture = crate::fixtures::basic(root.path()).unwrap();
    let mut job = fixture.state.jobs["job-1"].clone();
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({
            "host":"local", "started_at":wrq_core::UnixMillis::from_millis(1).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2).to_utc_text().unwrap(), "memory_limit":1,
            "usage":wrq_runner::ResourceUse::default(), "steps":[], "diagnostics":[]
        }))
        .unwrap(),
    );
    let expired = |_: &crate::Job, after| {
        Ok(wrq_runner::LogPage {
            lines: vec![LogLine {
                text: "logs expired by host retention".into(),
                ..omission(0)
            }],
            cursor: after,
        })
    };
    for after in [3, ATTEMPT_BASE + 7] {
        let page = wait_page(root.path(), &job, after, &expired).unwrap();
        assert_eq!(page.lines.len(), 1);
        assert!(page.cursor > after);
        assert_eq!(page.lines[0].sequence, page.cursor);
        let resumed = wait_page(root.path(), &job, page.cursor, &expired).unwrap();
        assert!(resumed.lines.is_empty());
        assert_eq!(resumed.cursor, page.cursor);
    }
}

#[test]
fn terminal_build_age_is_saved_without_new_records() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut log = BuildLog::default();
    log.save(
        root,
        "job",
        vec![("key/generation".into(), Vec::new())],
        512,
    )
    .unwrap();
    log.retention_age_secs = Some(86_400);
    log.save(root, "job", Vec::new(), 512).unwrap();
    assert_eq!(
        BuildLog::read(root, "job").unwrap().retention_age_secs,
        Some(86_400)
    );
}

#[test]
fn attempt_expiration_does_not_expire_a_build_feed() {
    let root = tempfile::tempdir().unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("local".into());
    job.ended_ms = Some(1000);
    coordinator.retention_policies.insert(
        "local".into(),
        crate::historical_log::RetentionPolicy::from(&wrq_runner::RunnerConfig {
            retention_age: std::time::Duration::ZERO,
            ..Default::default()
        }),
    );
    let mut log = BuildLog::default();
    log.retention_age_secs = Some(60);
    log.save(root.path(), "job-1", Vec::new(), 512).unwrap();
    wrq_runner::expired::save(
        &root.path().join("attempts"),
        &crate::pool_service_tests::ended_attempt(),
    )
    .unwrap();

    expire(&coordinator, 60_999);
    assert!(retained(root.path(), "job-1"));
    expire(&coordinator, 61_000);
    assert!(!retained(root.path(), "job-1"));
}

#[test]
fn build_failure_retention_age_is_read_from_the_saved_tail() {
    let root = tempfile::tempdir().unwrap();
    save_tail(root.path(), "job", &[], Some(86_400)).unwrap();
    let dir = root.path().join("attempts/image-builds");
    assert_eq!(db::retention_age(&dir, "job").unwrap(), Some(86_400));
}

#[test]
fn build_retention_preserves_rollback_and_large_ages() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut coordinator = crate::fixtures::basic(root).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().ended_ms = Some(1000);
    let mut log = BuildLog::default();
    for (age, now, kept) in [(1, 999, true), (u64::MAX, u64::MAX, true), (0, 999, false)] {
        log.retention_age_secs = Some(age);
        log.save(root, "job-1", Vec::new(), 512).unwrap();
        expire(&coordinator, now);
        assert_eq!(retained(root, "job-1"), kept);
    }
}

#[test]
fn build_log_bounds_empty_generations_and_resumes_known_ones() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut log = BuildLog::default();
    let key = |n| format!("{n:064x}/abcdefghijklmnop");
    let batches = (0..40).map(|n| (key(n), Vec::new())).collect();
    log.save(root, "job", batches, 512).unwrap();
    assert!(BuildLog::read(root, "job").unwrap().retained_bytes() <= 512);
    let mut log = BuildLog::read(root, "job").unwrap();
    assert!(log.cursors.contains_key(&key(0)));
    assert!(!log.cursors.contains_key(&key(39)));
    let line = LogLine {
        sequence: 1,
        service: "build:".into(),
        text: "kept".into(),
        newline: true,
        stream: Stream::Stdout,
        timestamp_ms: 0,
    };
    log.save(
        root,
        "job",
        vec![(key(39), vec![line.clone()]), (key(0), vec![line.clone()])],
        512,
    )
    .unwrap();
    let saved = BuildLog::read(root, "job").unwrap();
    assert!(saved.generations_omitted);
    assert_eq!(saved.resume_cursors().get(""), Some(&0));
    use std::os::unix::fs::MetadataExt as _;
    let published = fs::metadata(path(root, "job")).unwrap().ino();
    log.save(root, "job", vec![(key(0), vec![line])], 512)
        .unwrap();
    assert_eq!(fs::metadata(path(root, "job")).unwrap().ino(), published);
    assert_eq!(log.cursors[&key(0)], 1);
    assert_eq!(
        log.lines.iter().filter(|line| line.text == "kept").count(),
        1
    );
    assert!(BuildLog::read(root, "job").unwrap().retained_bytes() <= 512);
}

#[test]
fn build_log_compaction_preserves_cursor_and_rejects_duplicates() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let id = "job";
    let batches = |range: std::ops::RangeInclusive<u64>| {
        vec![(
            "key/generation".into(),
            range
                .map(|sequence| LogLine {
                    sequence,
                    text: format!("line-{sequence}"),
                    service: "build:".into(),
                    stream: Stream::Stdout,
                    newline: true,
                    timestamp_ms: 0,
                })
                .collect(),
        )]
    };
    let mut log = BuildLog::read(root, id).unwrap();
    log.save(root, id, batches(1..=1), 1024).unwrap();
    let mut log = BuildLog::read(root, id).unwrap();
    log.save(root, id, batches(1..=50), 1024).unwrap();
    assert_eq!(log.lines[0].sequence, 1);
    let marker = log
        .lines
        .iter()
        .position(|line| line.stream == Stream::Marker)
        .unwrap();
    assert_eq!(
        log.lines[marker].sequence + 1,
        log.lines[marker + 1].sequence
    );
    assert_eq!(log.lines.last().unwrap().sequence, 50);
    assert_eq!(log.cursors["key/generation"], 50);
    let fixture = crate::fixtures::basic(root).unwrap();
    let mut job = fixture.state.jobs["job-1"].clone();
    job.id = id.into();
    let marker_sequence = log.lines[marker].sequence;
    let before_marker = log.lines[marker - 1].sequence;
    let resumed = wait_page(root, &job, before_marker, &|_, _| unreachable!()).unwrap();
    assert_eq!(resumed.lines[0].sequence, marker_sequence);
    assert_eq!(resumed.lines[0].stream, Stream::Marker);
    let resumed = wait_page(root, &job, marker_sequence, &|_, _| unreachable!()).unwrap();
    assert_eq!(resumed.lines[0].sequence, marker_sequence + 1);
    assert_eq!(resumed.cursor, 50);
    let mut log = BuildLog::read(root, id).unwrap();
    log.save(root, id, batches(50..=51), 1024).unwrap();
    assert_eq!(log.lines.last().unwrap().sequence, 51);
    assert!(log
        .lines
        .windows(2)
        .all(|pair| pair[0].sequence < pair[1].sequence));
    fs::remove_file(path(root, id)).unwrap();
    fs::create_dir(path(root, id)).unwrap();
    assert!(BuildLog::read(root, id).is_err());
}
