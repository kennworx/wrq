//! `wrq self-update` and `wrq install`: fetch the client the runner runs and put it in place, so a
//! client always speaks the runner's protocol. The route is the runner's HTTP address
//! (`WRQ_URL`, else `https://wrq.pve.local`), and when that fails the Docker context of the config.
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use wrq_coordinator::Request;

const DEFAULT_URL: &str = "https://wrq.pve.local";
/// HTTP checksum and binary downloads keep their own deadline for transferring the executable.
const DOWNLOAD_SECONDS: u64 = 120;

/// The client the runner runs: its bytes, the checksum and the version the runner says for them.
struct Client {
    bytes: Vec<u8>,
    sha256: String,
    version: String,
}

fn over_http() -> Result<Client> {
    let url = std::env::var("WRQ_URL").unwrap_or_else(|_| DEFAULT_URL.into());
    let base = url.trim_end_matches('/');
    let timeout = Duration::from_secs(DOWNLOAD_SECONDS);
    #[cfg(test)]
    let timeout = crate::http_transport::deadline_fixture::scale(timeout);
    let agent = wrq_coordinator::http_tls::agent_builder()
        .timeout(timeout)
        .build();
    let get = |path: &str| {
        agent
            .get(&format!("{base}{path}"))
            .call()
            .with_context(|| format!("GET {base}{path}"))
    };
    for attempt in 0..2 {
        let response = get("/download/wrq.sha256")?;
        let identity = response.header("X-Wrq-Client-Identity").map(str::to_owned);
        let sum = response.into_string()?;
        let path = match identity {
            Some(identity)
                if identity.len() == 64 && identity.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                format!("/download/wrq?identity={identity}")
            }
            Some(_) => bail!("invalid client identity from runner"),
            None => "/download/wrq".to_owned(),
        };
        let reply = match agent.get(&format!("{base}{path}")).call() {
            Err(ureq::Error::Status(412, _)) if attempt == 0 => continue,
            result => result.with_context(|| format!("GET {base}{path}"))?,
        };
        let version = reply.header("X-Wrq-Version").unwrap_or_default().to_owned();
        let mut bytes = Vec::new();
        reply.into_reader().read_to_end(&mut bytes)?;
        let sha256 = sum.split_whitespace().next().unwrap_or_default().to_owned();
        return Ok(Client {
            bytes,
            sha256,
            version,
        });
    }
    bail!("runner client changed during download")
}

/// The runner reports its selected client path and checksum in its `version` answer.
fn through_docker() -> Result<Client> {
    let settings = crate::config::effective()?;
    let reply = crate::transport::call(&Request::new("version"))?;
    let sha256 = reply
        .runner_sha256
        .context("the runner reports no checksum for its client")?;
    // This fallback transfers the executable, not a coordinator RPC; it has no call deadline.
    let out = Command::new("docker")
        .args(["--context", &settings.context.value, "exec"])
        .args([
            &settings.runner.value,
            "cat",
            reply.runner_client_path.as_deref().unwrap_or("/proc/1/exe"),
        ])
        .output()
        .context("cannot run docker")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(Client {
        bytes: out.stdout,
        sha256,
        version: reply.runner_version.unwrap_or_default(),
    })
}

fn fetch() -> Result<Client> {
    let http = match over_http() {
        Ok(client) => return Ok(client),
        Err(error) => error,
    };
    through_docker().map_err(|docker| {
        anyhow!("cannot get the runner's client\n  over HTTP: {http:#}\n  through the Docker context: {docker:#}")
    })
}

/// What `<program> version` prints, or why it did not run.
fn version_of(program: &Path) -> Result<String> {
    let out = Command::new(program)
        .arg("version")
        .output()
        .with_context(|| format!("cannot run {}", program.display()))?;
    anyhow::ensure!(out.status.success(), "{} version failed", program.display());
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `target` with `suffix` after its whole name (`wrq` and `.old` make `wrq.old`).
fn beside(target: &Path, suffix: &str) -> PathBuf {
    let mut name = target.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    target.with_file_name(name)
}

/// Write `bytes` beside `target` and move them in at once, after the previous `target` is linked as
/// `<target>.old`. The new file must run, so a bad download never replaces a good client.
fn replace(target: &Path, bytes: &[u8]) -> Result<String> {
    let temp = beside(target, &format!(".new.{}", std::process::id()));
    let put = || -> Result<String> {
        fs::write(&temp, bytes)?;
        fs::set_permissions(&temp, fs::Permissions::from_mode(0o755))?;
        let now = version_of(&temp).context("the downloaded client does not run")?;
        if target.exists() {
            let old = beside(target, ".old");
            let _gone = fs::remove_file(&old);
            fs::hard_link(target, &old)?;
        }
        fs::rename(&temp, target)?;
        Ok(now)
    };
    let result = put();
    if result.is_err() {
        let _gone = fs::remove_file(&temp);
    }
    result
}

/// The runner serves a Linux x86-64 binary: only a machine of that kind can run it.
fn serves_this(os: &str, arch: &str) -> bool {
    os == "linux" && arch == "x86_64"
}

/// An error naming the platform when the runner's client cannot run on `os`/`arch`.
fn check_platform(os: &str, arch: &str) -> Result<()> {
    anyhow::ensure!(
        serves_this(os, arch),
        "the runner's client is a Linux x86-64 binary; this machine is {os}/{arch}"
    );
    Ok(())
}

/// Fetch the runner's client, check it against its checksum and put it at `target`.
fn update(target: &Path, out: &mut impl Write) -> Result<u8> {
    check_platform(std::env::consts::OS, std::env::consts::ARCH)?;
    let client = fetch()?;
    let got = format!("{:x}", Sha256::digest(&client.bytes));
    if got != client.sha256 {
        bail!(
            "checksum mismatch: the runner says {} and the download is {got}; nothing was changed",
            client.sha256
        );
    }
    let before = version_of(target).unwrap_or_else(|_| "no client".into());
    let now = replace(target, &client.bytes)?;
    writeln!(
        out,
        "{before} -> {now} (runner {}); written to {}, the previous one is {}",
        client.version,
        target.display(),
        beside(target, ".old").display()
    )?;
    Ok(0)
}

/// The sha256 of this executable, in hex.
fn own_sum() -> Option<String> {
    let bytes = fs::read(std::env::current_exe().ok()?).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

/// What `wrq version --runner` adds when this executable is not the runner's client (`runner_sha256`
/// is the checksum the runner reports): the way to the runner's build. Nothing on a machine the
/// runner's client cannot run on.
pub(crate) fn behind_note(runner_sha256: &str) -> Option<String> {
    let own = serves_this(std::env::consts::OS, std::env::consts::ARCH)
        .then(own_sum)
        .flatten()?;
    (own != runner_sha256)
        .then(|| "wrq: this client is not the runner's build; run `wrq self-update`".into())
}

/// `wrq self-update`: replace the running client, or the `wrq` in `to`.
pub(crate) fn self_update(to: Option<&Path>, out: &mut impl Write) -> Result<u8> {
    let target = match to {
        Some(dir) => dir.join("wrq"),
        None => std::env::current_exe()?,
    };
    update(&target, out)
}

/// The first of `dirs` a file can be made in, the directory made if need be.
fn first_writable(dirs: &[PathBuf]) -> Option<&PathBuf> {
    dirs.iter().find(|dir| {
        let probe = dir.join(format!(".wrq-probe.{}", std::process::id()));
        fs::create_dir_all(dir).is_ok()
            && fs::write(&probe, b"")
                .and_then(|()| fs::remove_file(&probe))
                .is_ok()
    })
}

/// `system` if a file can be made there, else `~/.local/bin` of `home`.
fn standard_dir(system: &Path, home: Option<PathBuf>) -> Result<PathBuf> {
    let dirs: Vec<PathBuf> = [system.to_path_buf()]
        .into_iter()
        .chain(home.map(|home| home.join(".local/bin")))
        .collect();
    first_writable(&dirs)
        .cloned()
        .context("no directory to install into: give one with --to")
}

/// `/usr/local/bin` if writable, else `~/.local/bin`.
fn default_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    standard_dir(Path::new("/usr/local/bin"), home)
}

/// `wrq install`: the `wrq` in `to`, else in the default directory.
pub(crate) fn install(to: Option<&Path>, out: &mut impl Write) -> Result<u8> {
    let dir = to.map_or_else(default_dir, |dir| Ok(dir.to_path_buf()))?;
    update(&dir.join("wrq"), out)
}

#[cfg(test)]
#[path = "tests/install_tests.rs"]
mod tests;
