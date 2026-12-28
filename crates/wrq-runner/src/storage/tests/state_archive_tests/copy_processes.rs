#[test]
fn inspect_stopped_missing_container() {
    let _fake = crate::MockEngine::install();
    let err = crate::state_select::inspect_stopped(
        "missing:/job/state",
        Instant::now() + Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn run_command_reports_unreaped_over_limit_and_lingering_child() {
    let _shim = docker_shim("#!/bin/sh\necho ok\n");
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(true));
    let err = crate::state_archive::run_command::<()>(
        &["diff", "c"],
        Instant::now() + Duration::from_secs(2),
        |_, _| Err(io::Error::new(io::ErrorKind::FileTooLarge, "too big")),
    )
    .unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(false));
    assert_eq!(err.kind(), io::ErrorKind::FileTooLarge);
    assert!(err
        .get_ref()
        .and_then(|e| e.downcast_ref::<crate::bounded::OverLimit>())
        .is_some_and(|limit| limit.unreaped));

    let _slow = docker_shim("#!/bin/sh\nexec sleep 5\n");
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_millis(20),
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(err
        .get_ref()
        .is_some_and(|e| e.is::<crate::bounded::Unreaped>()));

    // Reader timeout + FORCE_UNREAPED exercises RecvTimeoutError::Timeout and non-size Unreaped.
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(true));
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_millis(20),
        |_, _| {
            crate::clock::sleep_blocking(Duration::from_millis(120));
            Ok(())
        },
    )
    .unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|flag| flag.set(false));
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);

    // Non-zero exit with stderr and with empty stderr exercises diagnostics formatting.
    let _fail = docker_shim("#!/bin/sh\necho bad-stderr >&2\nexit 2\n");
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_secs(2),
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("bad-stderr"), "{err}");

    let _empty = docker_shim("#!/bin/sh\nexit 3\n");
    let err = crate::state_archive::run_command(
        &["diff", "c"],
        Instant::now() + Duration::from_secs(2),
        |_, _| Ok(()),
    )
    .unwrap_err();
    assert!(err.to_string().contains("no output"), "{err}");
}

#[test]
fn scan_diff_reader_handles_over_16_mib_diff_stream() {
    struct LargeDiffReader {
        remaining_noise_lines: usize,
        emitted_target: bool,
        buf: Vec<u8>,
        pos: usize,
    }

    impl io::Read for LargeDiffReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.buf.len() {
                self.buf.clear();
                self.pos = 0;
                if self.remaining_noise_lines > 0 {
                    let batch = self.remaining_noise_lines.min(512);
                    for _ in 0..batch {
                        self.buf.extend_from_slice(
                            b"C /tmp/noise/deep/nested/path/entry_0123456789abcdef\n",
                        );
                    }
                    self.remaining_noise_lines -= batch;
                } else if !self.emitted_target {
                    self.emitted_target = true;
                    self.buf
                        .extend_from_slice(b"A /job/state/scratch/checkpoint/MANIFEST\n");
                } else {
                    return Ok(0);
                }
            }
            let n = out.len().min(self.buf.len() - self.pos);
            out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    // 340,000 * 53 bytes ≈ 18.0 MiB (> old 16 MiB cap), streamed with O(1) memory.
    let reader = io::BufReader::new(LargeDiffReader {
        remaining_noise_lines: 340_000,
        emitted_target: false,
        buf: Vec::new(),
        pos: 0,
    });
    let found = crate::state_select::scan_diff_reader(reader, "/job/state/").unwrap();
    assert_eq!(found, PathBuf::from("scratch/checkpoint"));
}
