//! The client's global config file and the settings it feeds: which Docker context reaches the
//! runner (`context`, Docker's `default` unless configured) and its container name (`runner`, default
//! `wrq-runner`). One file for the machine, `$XDG_CONFIG_HOME/wrq/config.toml` (else
//! `~/.config/wrq/config.toml`), read on every command. A setting comes from the first of: the
//! `--context` flag, the environment (`WRQ_CONTEXT`, `WRQ_RUNNER_CONTAINER`), the file, the default.
//! The file also holds the HTTP URL and the submitter's owner label.

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::{
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

/// Where a setting's value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Source {
    Flag,
    Env,
    File(PathBuf),
    Default,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flag => f.write_str("flag"),
            Self::Env => f.write_str("env"),
            Self::File(path) => write!(f, "file {}", path.display()),
            Self::Default => f.write_str("default"),
        }
    }
}

/// One setting: its value and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Setting {
    pub value: String,
    pub source: Source,
}

/// The effective settings of one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Settings {
    pub context: Setting,
    pub runner: Setting,
    pub url: Setting,
    pub owner: Setting,
}

/// The file's keys; an unknown key is an error, not a silent typo.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    context: Option<String>,
    runner: Option<String>,
    url: Option<String>,
    owner: Option<String>,
}

const KEYS: [&str; 4] = ["context", "runner", "url", "owner"];

/// A context, container or owner name: letters, digits and `_ . + -`, starting with a letter or
/// digit. It is also what keeps the hand-written file free of escapes.
pub(crate) fn check_name(key: &str, value: &str) -> Result<()> {
    let mut chars = value.chars();
    let starts = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
    if starts && chars.all(|c| c.is_ascii_alphanumeric() || "_.+-".contains(c)) {
        return Ok(());
    }
    bail!("{key} `{value}` is not a name: use letters, digits and `_ . + -`, starting with a letter or digit")
}

/// The file at `path`: empty when there is none; an error naming the path (and the line, for a
/// syntax fault) when it cannot be read or is not a config.
fn read(path: &Path) -> Result<File> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(File::default()),
        Err(error) => bail!("cannot read {}: {error}", path.display()),
    };
    // One message, not a chain: the command line prints only the outermost error.
    let file: File =
        toml::from_str(&text).map_err(|error| anyhow!("{}: {error}", path.display()))?;
    for (key, value) in [
        ("context", &file.context),
        ("runner", &file.runner),
        ("owner", &file.owner),
    ] {
        if let Some(value) = value {
            check_name(key, value).map_err(|error| anyhow!("{}: {error}", path.display()))?;
        }
    }
    Ok(file)
}

/// The config file's path: under `XDG_CONFIG_HOME`, else `HOME/.config`; none without either.
pub(crate) fn config_path(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.is_empty());
    let base = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("wrq").join("config.toml"))
}

/// The settings from the flag, the environment and the file at `path`, in that order of precedence.
pub(crate) fn resolve(
    flag: Option<String>,
    env: &impl Fn(&str) -> Option<String>,
    path: Option<&Path>,
) -> Result<Settings> {
    let file = path.map(read).transpose()?.unwrap_or_default();
    let at = path.map(Path::to_path_buf).unwrap_or_default();
    let pick = |layers: [(Option<String>, Source); 3], default: &str| {
        layers
            .into_iter()
            .find_map(|(value, source)| {
                value
                    .filter(|value| !value.is_empty())
                    .map(|value| Setting { value, source })
            })
            .unwrap_or_else(|| Setting {
                value: default.into(),
                source: Source::Default,
            })
    };
    Ok(Settings {
        context: pick(
            [
                (flag, Source::Flag),
                (env("WRQ_CONTEXT"), Source::Env),
                (file.context, Source::File(at.clone())),
            ],
            "default",
        ),
        runner: pick(
            [
                (None, Source::Flag),
                (env("WRQ_RUNNER_CONTAINER"), Source::Env),
                (file.runner, Source::File(at.clone())),
            ],
            "wrq-runner",
        ),
        url: pick(
            [
                (None, Source::Flag),
                (None, Source::Env),
                (file.url, Source::File(at.clone())),
            ],
            "",
        ),
        owner: file.owner.map_or_else(
            || Setting {
                value: default_owner(env),
                source: Source::Default,
            },
            |value| Setting {
                value,
                source: Source::File(at),
            },
        ),
    })
}

/// Prefer the login name; a client without login variables can still resolve its account.
fn default_owner(env: &impl Fn(&str) -> Option<String>) -> String {
    ["USER", "LOGNAME"]
        .into_iter()
        .filter_map(env)
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| {
            Command::new("id")
                .arg("-un")
                .output()
                .ok()
                .filter(|out| out.status.success())
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .map(|name| name.trim().to_owned())
                .unwrap_or_default()
        })
}

/// The value of the `--context` flag, set once by `run`.
static FLAG: OnceLock<String> = OnceLock::new();

/// Remember the `--context` flag for the settings of this command.
pub(crate) fn set_flag(context: Option<&str>) {
    if let Some(context) = context {
        let _first = FLAG.set(context.to_owned());
    }
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The effective settings of this command: the flag, the process environment and the machine's file.
pub(crate) fn effective() -> Result<Settings> {
    resolve(
        FLAG.get().cloned(),
        &process_env,
        config_path(&process_env).as_deref(),
    )
}

/// Write `key = value` into the file at `path`, keeping the other keys; the file and its directory
/// are made when missing. Comments in an existing file are not kept.
pub(crate) fn set(path: &Path, key: &str, value: &str) -> Result<()> {
    if !KEYS.contains(&key) {
        bail!("unknown config key `{key}`: the keys are context, runner, url and owner");
    }
    if key == "url" {
        anyhow::ensure!(
            value.starts_with("http://") || value.starts_with("https://"),
            "url must use http or https"
        );
    } else {
        check_name(key, value)?;
    }
    let mut file = read(path)?;
    if key == "context" {
        file.context = Some(value.into());
    } else if key == "runner" {
        file.runner = Some(value.into());
    } else if key == "url" {
        file.url = Some(value.into());
    } else {
        file.owner = Some(value.into());
    }
    let text: String = [
        ("context", file.context),
        ("runner", file.runner),
        ("url", file.url),
        ("owner", file.owner),
    ]
    .into_iter()
    .filter_map(|(key, value)| {
        value.map(|value| format!("{key} = {}\n", serde_json::Value::String(value)))
    })
    .collect();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
}

/// `wrq config show`: the effective values and where each came from.
pub(crate) fn show(settings: &Settings, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        // Written by hand, `value` first and `context` before `runner`: the CI scripts read it with sed.
        let one = |setting: &Setting| {
            format!(
                "{{\"value\":{},\"source\":{}}}",
                serde_json::Value::from(setting.value.as_str()),
                serde_json::Value::from(setting.source.to_string())
            )
        };
        writeln!(
            out,
            "{{\"context\":{},\"runner\":{},\"url\":{},\"owner\":{}}}",
            one(&settings.context),
            one(&settings.runner),
            one(&settings.url),
            one(&settings.owner)
        )?;
    } else {
        for (key, setting) in [
            ("context", &settings.context),
            ("runner", &settings.runner),
            ("url", &settings.url),
            ("owner", &settings.owner),
        ] {
            writeln!(out, "{key} = {} (from {})", setting.value, setting.source)?;
        }
    }
    Ok(())
}

/// The daemon a Docker context points at (the host line of `docker context inspect`).
fn daemon_host(context: &str) -> Option<String> {
    let out = Command::new("docker")
        .args([
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
            context,
        ])
        .output()
        .ok()?;
    let host = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !host.is_empty()).then_some(host)
}

/// What to tell when the runner container is not on the context's daemon.
pub(crate) fn missing_runner(settings: &Settings, host: Option<&str>) -> String {
    format!(
        "context `{}` (from {}) points at {} and has no container {}; set it with `wrq config set context <name>`",
        settings.context.value,
        settings.context.source,
        host.unwrap_or("an unknown daemon"),
        settings.runner.value,
    )
}

/// Whether Docker's words say a container is not there (Docker's "No such container", Podman's
/// "no such container" suffix).
pub(crate) fn is_missing_container(said: &str) -> bool {
    said.to_ascii_lowercase().contains("no such container")
}

/// [`missing_runner`] for the daemon of the settings' context, looked up now.
pub(crate) fn explain_missing_runner(settings: &Settings) -> String {
    missing_runner(settings, daemon_host(&settings.context.value).as_deref())
}

/// `wrq config check`: whether the runner container is on the context's daemon, in words. Exit
/// 69 when it is not or the daemon does not answer.
pub(crate) fn check(settings: &Settings, out: &mut impl Write) -> Result<u8> {
    let docker = |args: &[&str]| {
        Command::new("docker")
            .args(["--context", &settings.context.value])
            .args(args)
            .output()
    };
    let Ok(inspected) = docker(&["container", "inspect", &settings.runner.value]) else {
        writeln!(out, "cannot run docker: is it installed and on PATH?")?;
        return Ok(69);
    };
    if inspected.status.success() {
        writeln!(
            out,
            "found container {} on context `{}` (from {})",
            settings.runner.value, settings.context.value, settings.context.source
        )?;
        return Ok(0);
    }
    let said = String::from_utf8_lossy(&inspected.stderr);
    if !is_missing_container(&said) {
        writeln!(
            out,
            "cannot ask context `{}` (from {}): {}",
            settings.context.value,
            settings.context.source,
            said.trim()
        )?;
        return Ok(69);
    }
    writeln!(out, "{}", explain_missing_runner(settings))?;
    let seen = docker(&["ps", "--all", "--format", "{{.Names}}"]).map(|seen| seen.stdout);
    let names = String::from_utf8_lossy(&seen.unwrap_or_default())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(", ");
    if names.is_empty() {
        writeln!(
            out,
            "that context sees no containers at all: it likely points at the wrong daemon"
        )?;
    } else {
        writeln!(out, "that context sees: {names}")?;
        writeln!(out, "likely cause: the context points at another daemon than the runner's, or the runner is named differently (`wrq config set runner <name>`)")?;
    }
    Ok(69)
}

/// Returns the saved CLI bearer token path (`$XDG_CONFIG_HOME/wrq/token` or `~/.config/wrq/token`).
pub(crate) fn auth_token_path() -> Option<PathBuf> {
    let config = config_path(&|name| std::env::var(name).ok())?;
    Some(config.parent()?.join("token"))
}

/// Loads the bearer token from `WRQ_TOKEN` or the saved token file.
pub(crate) fn load_auth_token() -> Option<String> {
    load_auth_token_with(
        &|name| std::env::var(name).ok(),
        auth_token_path().as_deref(),
    )
}

pub(crate) fn load_auth_token_with(
    env: &impl Fn(&str) -> Option<String>,
    path: Option<&Path>,
) -> Option<String> {
    if let Some(token) = env("WRQ_TOKEN") {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let text = fs::read_to_string(path?).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Saves a CLI bearer token to the user's config directory with `0600` permissions on Unix.
pub(crate) fn save_auth_token(token: &str) -> Result<PathBuf> {
    let path = auth_token_path()
        .context("cannot locate config directory (set XDG_CONFIG_HOME or HOME)")?;
    save_auth_token_at(&path, token)?;
    Ok(path)
}

pub(crate) fn save_auth_token_at(path: &Path, token: &str) -> Result<()> {
    path.parent().map(fs::create_dir_all).transpose()?;
    fs::write(path, format!("{}\n", token.trim()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Removes the saved CLI bearer token file, if present.
pub(crate) fn clear_auth_token() -> Result<bool> {
    let Some(path) = auth_token_path() else {
        return Ok(false);
    };
    clear_auth_token_at(&path)
}

pub(crate) fn clear_auth_token_at(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
#[path = "tests/config_tests.rs"]
mod tests;
