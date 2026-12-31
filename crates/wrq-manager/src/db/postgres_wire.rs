//! Synchronous PostgreSQL startup and statement framing.
//! Exchanges text parameters and rows with the coordinator store over TCP.

use super::{PgExecutor, PgParam, PostgresConfig};
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::Mutex,
    time::Duration,
};

/// Synchronous PostgreSQL v3.0 wire-protocol client over TCP.
pub struct PgWireClient {
    stream: Mutex<TcpStream>,
}

impl PgWireClient {
    /// Connect to PostgreSQL over TCP and complete the v3.0 startup handshake.
    pub fn connect(config: &PostgresConfig) -> Result<Self> {
        let addr = format!("{}:{}", config.host, config.port);
        let mut stream =
            TcpStream::connect(&addr).with_context(|| format!("connect postgres {addr}"))?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        write_startup(&mut stream, &config.user, &config.database)?;
        loop {
            let (tag, payload) = read_backend_message(&mut stream)?;
            match tag {
                b'R' => {
                    let code = read_i32_be(&payload, 0)?;
                    match code {
                        0 => {}
                        3 => {
                            let password = config.password.as_deref().unwrap_or("");
                            let mut body = password.as_bytes().to_vec();
                            body.push(0);
                            write_frontend_message(&mut stream, b'p', &body)?;
                        }
                        other => bail!("unsupported PostgreSQL auth method {other}"),
                    }
                }
                b'S' | b'K' => {}
                b'Z' => break,
                b'E' => bail!(
                    "PostgreSQL startup error: {}",
                    parse_error_message(&payload)
                ),
                other => bail!("unexpected PostgreSQL startup message `{}`", other as char),
            }
        }
        Ok(Self {
            stream: Mutex::new(stream),
        })
    }

    fn exec_extended(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>> {
        let mut stream = self
            .stream
            .lock()
            .map_err(|_| anyhow!("postgres stream mutex poisoned"))?;
        // Parse unnamed statement.
        let mut parse = Vec::new();
        parse.push(0); // unnamed statement
        parse.extend_from_slice(sql.as_bytes());
        parse.push(0);
        parse.extend_from_slice(&0i16.to_be_bytes()); // let server infer parameter types
        write_frontend_message(&mut stream, b'P', &parse)?;

        // Bind unnamed portal with text parameters and text results.
        let mut bind = Vec::new();
        bind.push(0); // unnamed portal
        bind.push(0); // unnamed statement
        bind.extend_from_slice(&0i16.to_be_bytes()); // all text parameter formats
        let param_count = i16::try_from(params.len()).context("too many SQL parameters")?;
        bind.extend_from_slice(&param_count.to_be_bytes());
        for param in params {
            match param {
                PgParam::Null => bind.extend_from_slice(&(-1i32).to_be_bytes()),
                PgParam::Text(text) => {
                    let len = i32::try_from(text.len()).context("parameter too large")?;
                    bind.extend_from_slice(&len.to_be_bytes());
                    bind.extend_from_slice(text.as_bytes());
                }
                PgParam::Int(value) => {
                    let s = value.to_string();
                    let len = i32::try_from(s.len()).context("parameter too large")?;
                    bind.extend_from_slice(&len.to_be_bytes());
                    bind.extend_from_slice(s.as_bytes());
                }
            }
        }
        bind.extend_from_slice(&0i16.to_be_bytes()); // all text result formats
        write_frontend_message(&mut stream, b'B', &bind)?;

        // Execute unnamed portal (0 = unlimited rows).
        let mut execute = vec![0u8];
        execute.extend_from_slice(&0i32.to_be_bytes());
        write_frontend_message(&mut stream, b'E', &execute)?;

        // Sync.
        write_frontend_message(&mut stream, b'S', &[])?;
        stream.flush()?;

        let mut rows = Vec::new();
        let mut first_error: Option<String> = None;
        loop {
            let (tag, payload) = read_backend_message(&mut stream)?;
            match tag {
                b'1' | b'2' | b'T' | b'C' | b'I' | b'n' | b'N' => {}
                b'D' => rows.push(parse_data_row(&payload)?),
                b'E' => {
                    if first_error.is_none() {
                        first_error = Some(parse_error_message(&payload));
                    }
                }
                b'Z' => break,
                other => bail!("unexpected PostgreSQL message `{}`", other as char),
            }
        }
        if let Some(err) = first_error {
            bail!("PostgreSQL query error: {err}");
        }
        Ok(rows)
    }
}

impl PgExecutor for PgWireClient {
    fn execute(&self, sql: &str, params: &[PgParam]) -> Result<u64> {
        let rows = self.exec_extended(sql, params)?;
        Ok(u64::try_from(rows.len()).unwrap_or(0))
    }

    fn query(&self, sql: &str, params: &[PgParam]) -> Result<Vec<Vec<Option<String>>>> {
        self.exec_extended(sql, params)
    }
}

fn write_startup(stream: &mut TcpStream, user: &str, database: &str) -> Result<()> {
    let mut body = Vec::new();
    body.extend_from_slice(&196_608i32.to_be_bytes()); // protocol 3.0
    body.extend_from_slice(b"user\0");
    body.extend_from_slice(user.as_bytes());
    body.push(0);
    body.extend_from_slice(b"database\0");
    body.extend_from_slice(database.as_bytes());
    body.push(0);
    body.push(0);
    let len = i32::try_from(body.len() + 4).context("startup message too large")?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

fn write_frontend_message(stream: &mut TcpStream, tag: u8, payload: &[u8]) -> Result<()> {
    let len = i32::try_from(payload.len() + 4).context("frontend message too large")?;
    stream.write_all(&[tag])?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(payload)?;
    Ok(())
}

fn read_backend_message(stream: &mut TcpStream) -> Result<(u8, Vec<u8>)> {
    let mut header = [0u8; 5];
    stream.read_exact(&mut header)?;
    let tag = header[0];
    let len = i32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    ensure!(len >= 4, "invalid PostgreSQL message length {len}");
    let payload_len = usize::try_from(len - 4).context("negative payload length")?;
    let mut payload = vec![0u8; payload_len];
    stream.read_exact(&mut payload)?;
    Ok((tag, payload))
}

fn read_i32_be(buf: &[u8], offset: usize) -> Result<i32> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow!("truncated PostgreSQL i32"))?;
    Ok(i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_data_row(payload: &[u8]) -> Result<Vec<Option<String>>> {
    let count_slice = payload
        .get(0..2)
        .ok_or_else(|| anyhow!("truncated PostgreSQL DataRow"))?;
    let count = usize::from(u16::from_be_bytes([count_slice[0], count_slice[1]]));
    let mut cols = Vec::with_capacity(count);
    let mut pos = 2usize;
    for _ in 0..count {
        let len = read_i32_be(payload, pos)?;
        pos += 4;
        if len < 0 {
            cols.push(None);
        } else {
            let n = usize::try_from(len).context("negative column length")?;
            let bytes = payload
                .get(pos..pos + n)
                .ok_or_else(|| anyhow!("truncated PostgreSQL column bytes"))?;
            cols.push(Some(String::from_utf8_lossy(bytes).into_owned()));
            pos += n;
        }
    }
    Ok(cols)
}

fn parse_error_message(payload: &[u8]) -> String {
    let mut pos = 0;
    while let Some(&code) = payload.get(pos) {
        pos += 1;
        if code == 0 {
            break;
        }
        let end = payload
            .get(pos..)
            .and_then(|rest| rest.iter().position(|&b| b == 0))
            .map_or(payload.len(), |rel| pos + rel);
        if code == b'M' {
            return String::from_utf8_lossy(payload.get(pos..end).unwrap_or(&[])).into_owned();
        }
        pos = end.saturating_add(1);
    }
    "unknown error".to_owned()
}
