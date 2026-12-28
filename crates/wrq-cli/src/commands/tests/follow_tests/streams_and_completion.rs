struct Fake(VecDeque<Result<Chunk>>);
impl ReplayClient for Fake {
    fn replay(&mut self, _id: &str, _cursor: Cursor) -> Result<Chunk> {
        self.0.pop_front().expect("unexpected replay")
    }
}

#[test]
fn follows_chunks_after_retry_and_reports_gap_and_end() {
    let chunk = |seq, text: &str, gap, ended, exit_code| Chunk {
        text: text.into(),
        stream: Some(wrq_runner::Stream::Stdout),
        service: Some("job".into()),
        next: Cursor { seq, offset: 0 },
        gap,
        ended,
        exit_code,
        phase: "queued".into(),
        more: false,
    };
    let mut client = Fake(VecDeque::from([
        Ok(chunk(1, "first\n", false, false, None)),
        Err(crate::transport::HttpFault("connection cut".into()).into()),
        Ok(chunk(1, "first\n", false, false, None)),
        Ok(chunk(4, "last\n", true, true, Some(7))),
    ]));
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut out,
            &mut err,
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {}
        )
        .unwrap(),
        7
    );
    assert_eq!(out, b"first\nlast\n");
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("wrq: output omitted by retention\n"));
}

#[test]
fn output_matches_exec_for_streams_and_sidecars() {
    use wrq_runner::{LogLine, Stream};
    let lines = vec![
        LogLine {
            sequence: 1,
            newline: true,
            timestamp_ms: 0,
            service: "job".into(),
            stream: Stream::Stdout,
            text: "out".into(),
        },
        LogLine {
            sequence: 2,
            newline: true,
            timestamp_ms: 0,
            service: "job".into(),
            stream: Stream::Stderr,
            text: "err".into(),
        },
        LogLine {
            sequence: 3,
            newline: true,
            timestamp_ms: 0,
            service: "sidecar".into(),
            stream: Stream::Stdout,
            text: "hidden".into(),
        },
        LogLine {
            sequence: 4,
            newline: true,
            timestamp_ms: 0,
            service: String::new(),
            stream: Stream::Marker,
            text: "wrq: output omitted by retention".into(),
        },
    ];
    for main in [Some("job"), None] {
        let mut expected_out = Vec::new();
        let mut expected_err = Vec::new();
        crate::client::replay(lines.clone(), main, &mut expected_out, &mut expected_err).unwrap();
        let mut client = Fake(
            lines
                .iter()
                .map(|line| {
                    Ok(Chunk {
                        text: if line.stream == Stream::Marker {
                            String::new()
                        } else if line.newline {
                            format!("{}\n", line.text)
                        } else {
                            line.text.clone()
                        },
                        stream: Some(line.stream),
                        service: Some(line.service.clone()),
                        next: Cursor {
                            seq: line.sequence + 1,
                            offset: 0,
                        },
                        gap: line.stream == Stream::Marker,
                        ended: line.sequence == 4,
                        exit_code: (line.sequence == 4).then_some(0),
                        phase: "queued".into(),
                        more: false,
                    })
                })
                .collect(),
        );
        let mut out = Vec::new();
        let mut err = Vec::new();
        follow_job(
            &mut client,
            "job",
            Cursor { seq: 1, offset: 0 },
            main,
            &mut out,
            &mut err,
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!((out, err), (expected_out, expected_err));
    }
}

#[test]
fn long_sleep_stops_promptly_on_interrupt() {
    let stop = AtomicBool::new(false);
    let mut sleeps = Vec::new();
    super::sleep_interruptibly(Duration::from_secs(10), &stop, &mut |duration| {
        sleeps.push(duration);
        stop.store(true, Ordering::Relaxed);
    });
    assert_eq!(sleeps, [Duration::from_millis(100)]);
}

#[test]
fn idle_waits_then_interrupts_before_next_replay() {
    let stop = AtomicBool::new(false);
    let mut client = Fake(VecDeque::from([Ok(Chunk {
        text: String::new(),
        stream: None,
        service: None,
        next: Cursor { seq: 0, offset: 0 },
        gap: false,
        ended: false,
        exit_code: None,
        phase: "queued".into(),
        more: false,
    })]));
    let mut waits = Vec::new();
    let result = follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut Vec::new(),
        &stop,
        Duration::from_millis(20),
        &mut |duration| {
            waits.push(duration);
            stop.store(true, Ordering::Relaxed);
        },
    );
    assert!(result.unwrap_err().is::<std::io::Error>());
    assert_eq!(waits.len(), 1);
    assert!(waits[0] <= Duration::from_secs(1));
    assert!(waits[0] >= Duration::from_millis(900));
}

#[test]
fn unterminated_stderr_gets_a_newline() {
    let mut client = Fake(VecDeque::from([Ok(Chunk {
        text: "error".into(),
        stream: Some(wrq_runner::Stream::Stderr),
        service: Some("job".into()),
        next: Cursor { seq: 2, offset: 0 },
        gap: false,
        ended: true,
        exit_code: Some(1),
        phase: "ended".into(),
        more: false,
    })]));
    let mut err = Vec::new();
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 1, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(err, b"error\n");
}

#[test]
fn refusal_and_missing_exit_code_are_errors() {
    for item in [
        Err(anyhow::anyhow!("refused")),
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 0, offset: 0 },
            gap: false,
            ended: true,
            exit_code: None,
            phase: "ended".into(),
            more: false,
        }),
    ] {
        let mut client = Fake(VecDeque::from([item]));
        let error = follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut Vec::new(),
            &mut Vec::new(),
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(!error.is::<crate::transport::ConnectionFault>());
    }
}

#[test]
fn expired_contact_is_a_connection_fault() {
    std::env::set_var("WRQ_RECONNECT_SECS", "0");
    let mut client = Fake(VecDeque::from([Err(crate::transport::HttpFault(
        "cut".into(),
    )
    .into())]));
    let mut err = Vec::new();
    let error = follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap_err();
    std::env::remove_var("WRQ_RECONNECT_SECS");
    assert!(error.is::<crate::transport::ConnectionFault>());
    assert!(error.to_string().contains("gave up after waiting 0 s"));
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("lost the coordinator, reconnecting"));
}

#[test]
fn immediately_ended_job_returns_exit_code() {
    let mut client = Fake(VecDeque::from([Ok(Chunk {
        text: String::new(),
        stream: None,
        service: None,
        next: Cursor { seq: 0, offset: 0 },
        gap: false,
        ended: true,
        exit_code: Some(0),
        phase: "ended".into(),
        more: false,
    })]));
    assert_eq!(
        follow_job(
            &mut client,
            "job",
            Cursor { seq: 0, offset: 0 },
            None,
            &mut Vec::new(),
            &mut Vec::new(),
            &AtomicBool::new(false),
            Duration::ZERO,
            &mut |_| {}
        )
        .unwrap(),
        0
    );
}
