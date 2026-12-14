//! The check of a version before the switch: its `manifest.toml` is read and the binary is asked
//! (`wrq version --check`) what it reports, so a version this runner cannot hand its clients and its
//! ledger to is refused while the old one still runs, with nothing changed.
use crate::switch::binary_of;
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

/// The schema of the ledger (`state.sqlite`) this build writes. A build reads and migrates the
/// ledgers of this schema and the lower ones, and refuses a higher one.
pub const LEDGER_SCHEMA: u32 = crate::ended_jobs::SCHEMA;

/// How long a binary has to answer `version --check`.
pub(crate) const ANSWER: Duration = Duration::from_secs(10);

/// What a version says about itself, in its manifest and from its binary.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facts {
    /// The protocol version it speaks.
    pub protocol: u32,
    /// The ledger schema it writes, and can read and migrate up from.
    pub ledger_schema: u32,
    /// Implements cooperative handover and launcher-owned reload deadlines.
    #[serde(default)]
    pub handover: bool,
    /// Supports starting on a private ledger and waiting for its publication.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub working_ledger: bool,
    /// Build retention honors the launcher's known-good pins.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retention_pins: bool,
}

impl Facts {
    /// What this build is.
    #[must_use]
    pub fn of_this_build() -> Self {
        Self {
            protocol: wrq_core::PROTOCOL_VERSION,
            ledger_schema: LEDGER_SCHEMA,
            handover: true,
            working_ledger: true,
            retention_pins: true,
        }
    }
}

/// The line `wrq version --check` prints: this build's [`Facts`] as JSON.
#[must_use]
pub fn check_line() -> String {
    serde_json::to_string(&Facts::of_this_build()).unwrap_or_default()
}

/// A version's `manifest.toml`.
#[derive(Deserialize)]
struct Manifest {
    version: String,
    protocol: u32,
    ledger_schema: u32,
}

/// Check that version `version` in the volume `root` can replace this build.
pub(crate) fn check(root: &Path, version: &str) -> Result<()> {
    require_live_switch(root, version, &checked_facts(root, version)?)
}

pub(crate) fn require_live_switch(root: &Path, version: &str, facts: &Facts) -> Result<()> {
    let supervised = crate::handover::supervised();
    // A launcher can publish the first pin after authorization, while the service drains.
    ensure!(
        facts.retention_pins
            || (!supervised
                && crate::fallback_pins_require_support(root).is_ok_and(|required| !required)),
        "version {version} cannot honor known-good build pins; use a pin-aware binary"
    );
    ensure!(
        facts.handover,
        "version {version} does not support cooperative handover; use a unit restart"
    );
    ensure!(
        std::env::var_os(crate::handover::TOKEN_ENV).is_none() || supervised,
        "launcher does not support cooperative handover; use a unit restart with the updated image"
    );
    Ok(())
}

pub(crate) fn checked_facts(root: &Path, version: &str) -> Result<Facts> {
    check_against(root, version, &Facts::of_this_build(), ANSWER)
}

/// [`check`] for a runner whose build is `running`, and a binary given `limit` to answer.
pub(crate) fn check_against(
    root: &Path,
    version: &str,
    running: &Facts,
    limit: Duration,
) -> Result<Facts> {
    check_facts(root, version, running, limit)
        .map_err(|why| anyhow!("version {version} is refused ({why:#}); nothing is changed"))
}

fn check_facts(root: &Path, version: &str, running: &Facts, limit: Duration) -> Result<Facts> {
    crate::check_version_layout(root, version)?;
    let binary = binary_of(root, version);
    let path = binary.with_file_name("manifest.toml");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let manifest: Manifest =
        toml::from_str(&text).with_context(|| format!("{} is not a manifest", path.display()))?;
    ensure!(
        manifest.version == version,
        "its manifest names version {}",
        manifest.version
    );
    let Manifest {
        protocol,
        ledger_schema,
        ..
    } = manifest;
    ensure!(
        wrq_core::accepts_from(protocol, running.protocol),
        "protocol {protocol} cannot serve the clients of protocol {}",
        running.protocol
    );
    ensure!(
        ledger_schema >= running.ledger_schema,
        "ledger schema {ledger_schema} cannot read the ledger, which is at {}",
        running.ledger_schema
    );
    let said = ask(&binary, limit)?;
    ensure!(
        said.protocol == protocol && said.ledger_schema == ledger_schema,
        "its binary reports protocol {} and ledger schema {}, its manifest says {protocol} and {ledger_schema}",
        said.protocol,
        said.ledger_schema
    );
    Ok(said)
}

/// Ask a launcher candidate for its advertised capabilities.
///
/// # Errors
/// Returns an error if the executable cannot report its facts before the deadline.
pub fn launcher_facts(binary: &Path) -> Result<Facts> {
    ask(binary, ANSWER)
}

/// Run `binary version --check` and read what it reports, giving up after `limit`.
fn ask(binary: &Path, limit: Duration) -> Result<Facts> {
    let (out, writer) = UnixStream::pair()?;
    out.set_nonblocking(true)?;
    let mut child = Command::new(binary)
        .args(["version", "--check"])
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer.try_clone()?))
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot run {}", binary.display()))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() >= limit {
            child.kill()?;
            child.wait()?;
            bail!("its binary did not answer `version --check` in time");
        }
        thread::sleep(Duration::from_millis(10));
    };
    ensure!(status.success(), "its binary failed `version --check`");
    read_facts(out, &writer)
}

pub(super) fn read_facts(out: UnixStream, writer: &UnixStream) -> Result<Facts> {
    // A concurrent fork can briefly inherit the writer before exec closes it. The probed
    // child has exited, so end writes on the socket itself without waiting for those copies.
    writer.shutdown(Shutdown::Write)?;
    let mut said = String::new();
    out.take(4097)
        .read_to_string(&mut said)
        .context("incomplete version --check reply")?;
    ensure!(
        said.len() <= 4096,
        "version --check reply exceeds 4096 bytes"
    );
    serde_json::from_str(said.trim())
        .context("its binary does not report its protocol and ledger schema")
}
