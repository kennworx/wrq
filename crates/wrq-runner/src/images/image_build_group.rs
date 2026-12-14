//! Optional Podman pod cgroup for one execution of a shared image build.
//! Uses the container engine's native libpod pod API (`create`, `kill`, `remove`) over `podman.sock`
//! so image builds can be hard-stopped without any host-side helper daemon.

use crate::socket_client;
use sha2::{Digest, Sha256};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const BUILD_POD_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct BuildGroup {
    socket: PathBuf,
    pub(crate) unit: String,
    pub(crate) parent: String,
    pub(crate) iidfile: PathBuf,
}

impl BuildGroup {
    pub(crate) fn create(
        socket: &Path,
        instance: &str,
        key: &str,
        generation: u64,
        iidfile: PathBuf,
    ) -> io::Result<Option<Self>> {
        let hash = Sha256::digest(format!("{instance}/{key}/{generation}"));
        let unit = format!("wrqbuild{hash:x}");
        let sock = socket.to_path_buf();
        let pod_name = unit.clone();
        let Some(parent) = crate::block_on_io(async move {
            socket_client::create_pod(&sock, &pod_name, None, None, BUILD_POD_TIMEOUT).await
        })?
        else {
            return Ok(None);
        };
        if !valid_parent(&parent) {
            let sock = socket.to_path_buf();
            let pod_name = unit.clone();
            let _ = crate::block_on_io(async move {
                socket_client::remove_pod(&sock, &pod_name, BUILD_POD_TIMEOUT).await
            });
            return Err(io::Error::other(
                "podman pod inspect did not return a valid cgroup path",
            ));
        }
        Ok(Some(Self {
            socket: socket.into(),
            unit,
            parent,
            iidfile,
        }))
    }

    pub(crate) fn kill(&self) -> io::Result<()> {
        let socket = self.socket.clone();
        let unit = self.unit.clone();
        crate::block_on_io(async move {
            socket_client::kill_pod(&socket, &unit, BUILD_POD_TIMEOUT).await
        })
    }

    pub(crate) fn remove(self) -> bool {
        let socket = self.socket.clone();
        let unit = self.unit.clone();
        if let Err(error) = crate::block_on_io(async move {
            socket_client::remove_pod(&socket, &unit, BUILD_POD_TIMEOUT).await
        }) {
            eprintln!("wrq: could not remove build pod {}: {error}", self.unit);
            return false;
        }
        true
    }
}

/// The legacy client writes --iidfile from the engine's auxiliary success record. A clean
/// EOF can also yield exit zero, so an absent or malformed file is not a success receipt.
pub(crate) fn image_id(path: &Path) -> Option<String> {
    let mut id = String::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(72).read_to_string(&mut id))
        .ok()?;
    id.strip_prefix("sha256:")
        .is_some_and(crate::image_build::build_key)
        .then_some(id)
}

/// The Podman 5.4.2 compatibility handler emits the Buildah `building at STEP` error only
/// after its build returns. The legacy Docker CLI writes that API error to its own stderr;
/// Podman sends RUN stdout and stderr as stream records, which the CLI writes to stdout.
/// Accept only a complete final diagnostic on the separate CLI stderr, not a printed
/// build line, a disconnect diagnostic, or an exit status alone.
pub(crate) fn relay_stderr(stderr: impl Read, mut log: impl Write) -> io::Result<bool> {
    let mut stderr = BufReader::new(stderr);
    let mut line = Vec::new();
    let mut at_start = true;
    let mut rejected = false;
    while stderr.by_ref().take(8192).read_until(b'\n', &mut line)? != 0 {
        let complete = line.ends_with(b"\n");
        if !at_start || !complete || !line.iter().all(u8::is_ascii_whitespace) {
            rejected = at_start && complete && line.starts_with(b"building at STEP \"");
        }
        log.write_all(&line)?;
        at_start = complete;
        line.clear();
    }
    Ok(rejected)
}

fn valid_parent(path: &str) -> bool {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    !trimmed.is_empty()
        && trimmed.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-@".contains(&byte))
        })
}
