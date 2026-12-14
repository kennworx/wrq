//! Read Docker's framed logs before the CLI flattens them. Each daemon message has its own
//! timestamp prefix, including continuation messages without a newline. Strip those prefixes at
//! frame boundaries only, retaining the first timestamp of each logical line and all job bytes.

use crate::{
    docker::Container,
    logs::{read_stream_partial, Collected, LogCursor, Stream},
    runner::{Error, Result},
};
use std::{
    io::{self, BufRead, BufReader, Cursor, Read, Write},
    process::{Command, Stdio},
};

pub(crate) fn collect(
    container: &Container,
    service: &str,
    counts: [usize; 2],
    cursors: [LogCursor; 2],
    cap: usize,
    retry_interval: std::time::Duration,
    deadline: std::time::Instant,
) -> [Result<Collected>; 2] {
    let [stdout_seen, stderr_seen] = counts;
    let [stdout_cursor, stderr_cursor] = cursors;
    [
        collect_stream(
            container,
            service,
            (Stream::Stdout, 1),
            stdout_seen,
            stdout_cursor,
            cap,
            retry_interval,
            deadline,
        ),
        collect_stream(
            container,
            service,
            (Stream::Stderr, 2),
            stderr_seen,
            stderr_cursor,
            cap,
            retry_interval,
            deadline,
        ),
    ]
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal stream reader passes cursor and deadline explicitly"
)]
fn collect_stream(
    container: &Container,
    service: &str,
    stream: (Stream, u8),
    seen: usize,
    cursor: LogCursor,
    cap: usize,
    retry_interval: std::time::Duration,
    deadline: std::time::Instant,
) -> Result<Collected> {
    match request_stream(container, service, stream, seen, cursor, cap, deadline) {
        Err(Error::LogHttp(_)) => {
            std::thread::sleep(
                retry_interval.min(deadline.saturating_duration_since(std::time::Instant::now())),
            );
            request_stream(container, service, stream, seen, cursor, cap, deadline)
        }
        result => result,
    }
}

fn request_stream(
    container: &Container,
    service: &str,
    (stream, stream_id): (Stream, u8),
    seen: usize,
    cursor: LogCursor,
    cap: usize,
    deadline: std::time::Instant,
) -> Result<Collected> {
    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Ok(Collected {
            timed_out: true,
            ..Collected::default()
        });
    }
    let parameter = if stream == Stream::Stdout {
        "stdout"
    } else {
        "stderr"
    };
    // Let Docker resolve its daemon connection, including socket/context configuration. HTTP/1.0
    // closes the response at EOF instead of applying HTTP chunking around Docker's log frames.
    let remaining = deadline
        .checked_duration_since(std::time::Instant::now())
        .unwrap_or(std::time::Duration::from_millis(1));
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let (status, reader) = match engine.container_logs_stream(
            &container.id,
            parameter,
            cursor.since_secs(),
            remaining,
        ) {
            Ok(reply) => reply,
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                return Ok(Collected {
                    timed_out: true,
                    ..Default::default()
                });
            }
            Err(error) => {
                return Err(Error::Docker(format!(
                    "Docker log connection failed: {error}"
                )));
            }
        };
        if !(200..300).contains(&status) {
            return Err(Error::LogHttp(status));
        }
        let (mut collected, error) = read_stream_partial(
            LogFrames::new(reader, stream_id),
            service,
            stream,
            seen,
            cursor,
            cap,
            !container.state.running,
        );
        match error {
            Some(Error::Io(error))
                if error.kind() == io::ErrorKind::TimedOut
                    || (error.kind() == io::ErrorKind::UnexpectedEof && collected.count > 0) =>
            {
                collected.timed_out = true;
            }
            Some(error) => return Err(error),
            None => {}
        }
        return Ok(collected);
    }
    let seconds = remaining
        .as_secs()
        .saturating_add(u64::from(remaining.subsec_nanos() > 0));
    let started = std::time::Instant::now();
    let mut child = Command::new("timeout")
        .args([
            "-k",
            "1",
            &seconds.to_string(),
            "docker",
            "system",
            "dial-stdio",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result: Result<(Collected, Option<Error>)> = (|| {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Invalid("missing Docker stdin pipe".into()))?;
        let since = cursor
            .since_secs()
            .map_or_else(String::new, |secs| format!("&since={secs}"));
        write!(
            stdin,
            "GET /containers/{}/logs?{parameter}=1&timestamps=1{since} HTTP/1.0\r\nHost: docker\r\n\r\n",
            container.id
        )?;
        // Keep stdin open until the response ends: closing the connection's write side early can
        // cancel Docker's request context before all log frames have been sent.
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Invalid("missing Docker stdout pipe".into()))?;
        Ok(read_stream_partial(
            LogFrames::new(response(stdout)?, stream_id),
            service,
            stream,
            seen,
            cursor,
            cap,
            !container.state.running,
        ))
    })();
    // Close pipes before waiting even on a malformed response, so the daemon writer cannot block.
    let status = child.wait()?;
    if deadline_status(
        status,
        started.elapsed() >= std::time::Duration::from_secs(seconds),
    ) {
        let mut collected = result.map(|(collected, _)| collected).unwrap_or_default();
        collected.timed_out = true;
        return Ok(collected);
    }
    if !status.success() {
        return Err(Error::Docker(format!(
            "Docker log connection failed: {status}"
        )));
    }
    let (mut collected, error) = result?;
    match error {
        Some(Error::Io(error))
            if error.kind() == io::ErrorKind::UnexpectedEof && collected.count > 0 =>
        {
            collected.timed_out = true;
        }
        Some(error) => return Err(error),
        None => {}
    }
    Ok(collected)
}

pub(crate) fn deadline_status(status: std::process::ExitStatus, expired: bool) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status.code() == Some(124)
        || (expired && (status.code() == Some(137) || status.signal() == Some(9)))
}

pub(crate) fn response(reader: impl Read) -> Result<impl Read> {
    let mut reader = BufReader::new(reader);
    let mut header = Vec::new();
    reader.by_ref().take(8192).read_until(b'\n', &mut header)?;
    if !header.starts_with(b"HTTP/1.0 200 ") {
        let text = String::from_utf8_lossy(&header);
        if let Some(status) = text
            .strip_prefix("HTTP/1.0 ")
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|code| code.parse::<u16>().ok())
            .filter(|code| (400..600).contains(code))
        {
            return Err(Error::LogHttp(status));
        }
        return Err(Error::Docker(text.into_owned()));
    }
    let mut total = header.len();
    loop {
        header.clear();
        reader.by_ref().take(8192).read_until(b'\n', &mut header)?;
        total += header.len();
        if header == b"\r\n" {
            return Ok(reader);
        }
        if header.last() != Some(&b'\n') || total > 65536 {
            return Err(Error::Invalid("invalid Docker log response headers".into()));
        }
    }
}

pub(crate) struct LogFrames<R> {
    reader: R,
    stream_id: u8,
    remaining: u32,
    // Docker uses fixed nanoseconds and UTC; Podman can use seconds and a numeric offset.
    timestamp: Cursor<Vec<u8>>,
    line_start: bool,
}

impl<R: Read> LogFrames<R> {
    pub(crate) fn new(reader: R, stream_id: u8) -> Self {
        Self {
            reader,
            stream_id,
            remaining: 0,
            timestamp: Cursor::new(Vec::new()),
            line_start: true,
        }
    }

    fn next_frame(&mut self) -> io::Result<bool> {
        let mut first = [0];
        if self.reader.read(&mut first)? == 0 {
            return Ok(false);
        }
        let mut rest = [0; 7];
        self.reader.read_exact(&mut rest)?;
        let [reserved1, reserved2, reserved3, a, b, c, d] = rest;
        let length = u32::from_be_bytes([a, b, c, d]);
        if first != [self.stream_id] || [reserved1, reserved2, reserved3] != [0; 3] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Docker log frame",
            ));
        }
        // Read only within this frame, with a fixed bound even for a corrupt advertised length.
        let mut timestamp = Vec::new();
        for _ in 0..length.min(64) {
            let mut byte = [0];
            self.reader.read_exact(&mut byte)?;
            timestamp.push(byte[0]);
            if byte[0] == b' ' {
                break;
            }
        }
        let prefix = u32::try_from(timestamp.len()).map_err(io::Error::other)?;
        let valid = std::str::from_utf8(&timestamp)
            .ok()
            .and_then(|text| text.strip_suffix(' '))
            .is_some_and(|text| chrono::DateTime::parse_from_rfc3339(text).is_ok());
        if !valid || prefix >= length {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Docker log timestamp",
            ));
        }
        self.timestamp = Cursor::new(timestamp);
        if !self.line_start {
            self.timestamp.set_position(u64::from(prefix));
        }
        self.remaining = length - prefix;
        Ok(true)
    }
}

impl<R: Read> Read for LogFrames<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        loop {
            let timestamp = self.timestamp.read(buffer)?;
            if timestamp != 0 {
                return Ok(timestamp);
            }
            if self.remaining != 0 {
                let limit = buffer
                    .len()
                    .min(usize::try_from(self.remaining).unwrap_or(usize::MAX));
                let (available, _) = buffer.split_at_mut(limit);
                let count = self.reader.read(available)?;
                if count == 0 {
                    return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
                }
                self.remaining -= u32::try_from(count).map_err(io::Error::other)?;
                self.line_start = buffer.get(count - 1) == Some(&b'\n');
                return Ok(count);
            }
            if !self.next_frame()? {
                return Ok(0);
            }
        }
    }
}
