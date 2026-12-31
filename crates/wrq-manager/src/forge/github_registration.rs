//! Configure an official Actions runner on the manager without starting its listener.
//! Only the allowlisted registration files travel to the one-job container.

use std::{
    fs,
    io::{ErrorKind, Read},
    os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt},
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use url::Url;

use super::{github_api, registration, GithubCiRequest, Job, SecretBytes};

#[cfg(test)]
#[path = "tests/github_registration_tests.rs"]
mod tests;

// The official image runs as a non-root user. Unlike sticky /tmp, its working
// directory permits removing a root-owned archive installed by the engine.
pub(super) const TARGET: &str = "/home/runner/.wrq-registration.tar";
pub(super) const BOOTSTRAP: &str =
    "unset ACTIONS_RUNNER_PRINT_LOG_TO_STDOUT GITHUB_ACTIONS_RUNNER_HTTPTRACE\n\
    (umask 077; tar -xkf .wrq-registration.tar)\n\
    rm .wrq-registration.tar\n\
    exec ./run.sh --once";

pub(super) fn acquire(
    job: &Job,
    ci: &GithubCiRequest,
    token: &str,
    install: Option<&Path>,
) -> Result<SecretBytes> {
    registration::acquire(
        job,
        |id, name| github_api::runner_availability(ci, token, id, name),
        |name| {
            let install =
                install.context("GitHub registration reuse requires WRQ_GITHUB_RUNNER_DIR")?;
            create(ci, token, name, install, &std::env::temp_dir())
        },
    )
}

fn registration_url(ci: &GithubCiRequest) -> Result<Url> {
    let mut url = Url::parse(&ci.api_url)?;
    if let Some(host) = url.host_str().and_then(|host| host.strip_prefix("api.")) {
        if host == "github.com" || host.ends_with(".ghe.com") {
            let web = host.to_owned();
            url.set_host(Some(&web))?;
        }
    }
    ensure!(
        matches!(url.path(), "/" | "/api/v3"),
        "unsupported GitHub API path for runner registration"
    );
    let scope = ci
        .scope_prefix
        .strip_prefix("/orgs/")
        .or_else(|| ci.scope_prefix.strip_prefix("/repos/"))
        .context("invalid GitHub runner scope")?;
    url.set_path(scope);
    Ok(url)
}

fn create(
    ci: &GithubCiRequest,
    token: &str,
    name: &str,
    install: &Path,
    temp: &Path,
) -> Result<(u64, SecretBytes)> {
    let url = registration_url(ci)?;
    ensure!(
        ci.labels.iter().all(|label| !label.contains(',')),
        "GitHub runner labels cannot contain commas"
    );
    let root = isolated_runner(install, temp)?;
    let mut command = Command::new(root.path().join("bin/Runner.Listener"));
    command
        .current_dir(root.path())
        .env_clear()
        .env("HOME", root.path())
        .env("TMPDIR", root.path())
        .env("PATH", "/usr/bin:/bin")
        .env("DOTNET_EnableDiagnostics", "0")
        .args([
            "configure",
            "--unattended",
            "--disableupdate",
            "--no-default-labels",
            "--url",
            url.as_str(),
            "--name",
            name,
        ])
        .env("ACTIONS_RUNNER_INPUT_LABELS", ci.labels.join(","));
    if let Some(ca) = &ci.ca_file {
        command.env("SSL_CERT_FILE", ca);
    }
    if ci.scope_prefix.starts_with("/orgs/") {
        let group = github_api::runner_group_name(
            &ci.api_url,
            token,
            &ci.scope_prefix,
            ci.runner_group_id,
        )?;
        command.env("ACTIONS_RUNNER_INPUT_RUNNERGROUP", group);
    } else {
        ensure!(
            ci.runner_group_id == 1,
            "repository runners require the default group"
        );
    }
    command.env(
        "ACTIONS_RUNNER_INPUT_TOKEN",
        github_api::registration_token(&ci.api_url, token, &ci.scope_prefix)?,
    );
    configure(command, Duration::from_secs(60))?;
    let (id, secret) = bundle(root.path(), name, ci.runner_group_id, url.as_str())?;
    root.close()
        .context("cannot remove GitHub configuration directory")?;
    ensure!(
        matches!(
            github_api::runner_availability(ci, token, id, name)?,
            registration::Availability::Ready
        ),
        "cannot verify newly configured GitHub runner"
    );
    Ok((id, secret))
}

fn isolated_runner(install: &Path, temp: &Path) -> Result<tempfile::TempDir> {
    ensure!(
        install.is_absolute(),
        "WRQ_GITHUB_RUNNER_DIR must be absolute"
    );
    ensure!(
        install.join("bin/Runner.Listener").is_file(),
        "missing bin/Runner.Listener in WRQ_GITHUB_RUNNER_DIR"
    );
    let root = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(temp)?;
    // HostContext derives its configuration root from the entry assembly's
    // location, not cwd. Keep both the executable and that assembly local.
    let bin = root.path().join("bin");
    fs::create_dir(&bin)?;
    for entry in fs::read_dir(install.join("bin")).context("cannot read Actions runner bin")? {
        let entry = entry?;
        let name = entry.file_name();
        let target = bin.join(&name);
        if name == "Runner.Listener" || name == "Runner.Listener.dll" {
            fs::copy(entry.path(), target)?;
        } else {
            symlink(entry.path(), target)?;
        }
    }
    symlink(install.join("externals"), root.path().join("externals"))?;
    Ok(root)
}

fn configure(mut command: Command, timeout: Duration) -> Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("cannot run Actions Runner.Listener configure")?;
    drop(command);
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "GitHub runner configuration failed ({status})"
            );
            return Ok(());
        }
        if start.elapsed() >= timeout {
            child.kill()?;
            child.wait()?;
            anyhow::bail!("GitHub runner configuration timed out");
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(25));
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    agent_id: u64,
    agent_name: String,
    pool_id: u64,
    git_hub_url: String,
    #[serde(default)]
    ephemeral: bool,
}

fn bundle(root: &Path, name: &str, group: u64, url: &str) -> Result<(u64, SecretBytes)> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut id = None;
    for file in [
        ".runner",
        ".credentials",
        ".credentials_rsaparams",
        ".runner_migrated",
        ".credentials_migrated",
    ] {
        let mut input = match fs::File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(root.join(file))
        {
            Err(e) if file.ends_with("_migrated") && e.kind() == ErrorKind::NotFound => continue,
            result => result.with_context(|| format!("cannot open GitHub runner {file}"))?,
        };
        let meta = input.metadata()?;
        ensure!(
            meta.is_file() && meta.len() > 0,
            "invalid GitHub runner {file}"
        );
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o600);
        header.set_size(meta.len());
        if file.starts_with(".runner") {
            let mut data = Vec::new();
            input.read_to_end(&mut data)?;
            // Runner's IOUtil.SaveObject writes UTF-8 with a byte order mark.
            let json = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
            let settings: Settings = serde_json::from_slice(json)
                .map_err(|_decode| anyhow::anyhow!("invalid GitHub runner settings"))?;
            ensure!(
                settings.agent_id != 0
                    && id.is_none_or(|id| id == settings.agent_id)
                    && settings.agent_name == name
                    && settings.pool_id == group
                    && settings.git_hub_url == url
                    && !settings.ephemeral,
                "unexpected configured GitHub runner identity"
            );
            id = Some(settings.agent_id);
            archive.append_data(&mut header, file, data.as_slice())?;
        } else {
            archive.append_data(&mut header, file, input)?;
        }
    }
    Ok((
        id.context("missing GitHub runner ID")?,
        SecretBytes(archive.into_inner()?),
    ))
}
