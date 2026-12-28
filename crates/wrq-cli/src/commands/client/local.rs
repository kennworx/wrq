//! Local client configuration, login and forge checks.
//! Dispatches commands that do not submit or observe jobs.

use super::{
    fs, install, ClientCommand, ConfigCommand, Context, GiteaCommand, GithubCommand, Path, Result,
    Write,
};
use crate::config;

/// `wrq forgejo check`: 0 when the registration and the API token are good, else 1.
pub(super) fn forgejo_check(config: &Path, out: &mut impl Write) -> Result<u8> {
    let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)
        .map_err(|error| anyhow::anyhow!("host config {}: {error}", config.display()))?;
    let forgejo = parsed
        .only_forgejo()
        .context("forgejo check needs exactly one [forges.<name>] table")?;
    Ok(u8::from(!wrq_manager::forgejo_check::check(forgejo, out)?))
}

/// `wrq github check`: inspect one configured GitHub forge without starting jobs.
fn github_check(
    config: &Path,
    pool_host: Option<(&Path, &str)>,
    name: Option<&str>,
    out: &mut impl Write,
) -> Result<u8> {
    let (config, accept) = match pool_host {
        Some((pool, host)) => wrq_manager::host_policy(pool, host)?,
        None => (config.to_path_buf(), None),
    };
    let parsed = wrq_core::HostConfig::parse(&fs::read_to_string(config)?)?;
    let mut forges = parsed.forges.iter().filter_map(|(key, forge)| match forge {
        wrq_core::ForgeConfig::Github(config) if name.is_none_or(|name| name == key) => {
            Some(config)
        }
        _ => None,
    });
    let github = forges.next().context("no matching GitHub table")?;
    anyhow::ensure!(
        forges.next().is_none(),
        "select a GitHub table with --forge"
    );
    wrq_manager::github::check(github, accept, out)?;
    Ok(0)
}

fn login_url(base: &str, provider: Option<&str>) -> String {
    let mut url = format!("{base}/auth/login?mode=cli");
    if let Some(name) = provider {
        url.push_str("&provider=");
        url.push_str(name);
    }
    url
}

fn login_subject(body: &str) -> Result<String> {
    let info: serde_json::Value = serde_json::from_str(body)?;
    Ok(info
        .get("email")
        .and_then(serde_json::Value::as_str)
        .or_else(|| info.get("sub").and_then(serde_json::Value::as_str))
        .unwrap_or("authenticated user")
        .to_owned())
}

fn verify_login_token(base: &str, token: &str) -> Result<String> {
    let agent = wrq_manager::http_tls::agent_builder()
        .timeout(std::time::Duration::from_secs(10))
        .build();
    let reply = agent
        .get(&format!("{base}/auth/me"))
        .set("Authorization", &format!("Bearer {token}"))
        .call();
    let body = match reply {
        Ok(response) => response.into_string()?,
        Err(ureq::Error::Status(401, _)) => anyhow::bail!("token rejected by {base}/auth/me (401)"),
        Err(error) => anyhow::bail!("failed to verify token with {base}/auth/me: {error}"),
    };
    login_subject(&body)
}

fn read_login_token(out: &mut impl Write) -> Result<String> {
    write!(out, "Paste the token shown in the browser: ")?;
    out.flush()?;
    let mut token = String::new();
    std::io::stdin().read_line(&mut token)?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        anyhow::bail!("no token entered");
    }
    Ok(trimmed.to_owned())
}

fn login_base_url() -> Result<String> {
    let settings = crate::config::effective()?;
    let base = settings.url.value.trim().trim_end_matches('/');
    if base.is_empty() {
        anyhow::bail!("WRQ_URL (or `wrq config set url <url>`) is required to log in");
    }
    Ok(base.to_owned())
}

fn save_verified_login(base: &str, token: &str, out: &mut impl Write) -> Result<u8> {
    let who = verify_login_token(base, token)?;
    let path = crate::config::save_auth_token(token)?;
    let display = path.display();
    writeln!(out, "signed in as {who} (token saved to {display})")?;
    Ok(0)
}

pub(super) fn login(provider: Option<&str>, out: &mut impl Write) -> Result<u8> {
    let base = login_base_url()?;
    let url = login_url(&base, provider);
    writeln!(out, "Open this URL in your browser to sign in:\n  {url}\n")?;
    let token = read_login_token(out)?;
    save_verified_login(&base, &token, out)
}

pub(super) fn logout(out: &mut impl Write) -> Result<u8> {
    if crate::config::clear_auth_token()? {
        writeln!(out, "signed out (saved token removed)")?;
    } else {
        writeln!(out, "already signed out")?;
    }
    Ok(0)
}

/// The commands about this machine's client.
pub(super) fn client(command: &ClientCommand, out: &mut impl Write) -> Result<u8> {
    match command {
        ClientCommand::Github {
            command:
                GithubCommand::Check {
                    config,
                    pool,
                    host,
                    forge,
                },
        } => github_check(
            config,
            pool.as_deref().zip(host.as_deref()),
            forge.as_deref(),
            out,
        ),
        ClientCommand::Gitea {
            command:
                GiteaCommand::Check {
                    api_url,
                    token_file,
                },
        } => Ok(u8::from(!wrq_manager::gitea::check(
            api_url, token_file, out,
        )?)),
        ClientCommand::Hosts { json } => crate::hosts::run(*json, out),
        ClientCommand::Config { command } => config(command, out),
        ClientCommand::SelfUpdate { to } => install::self_update(to.as_deref(), out),
        ClientCommand::Install { to } => install::install(to.as_deref(), out),
    }
}

/// `wrq config show|set|check`: the client's own settings, which need no runner.
fn config(command: &ConfigCommand, out: &mut impl Write) -> Result<u8> {
    match command {
        ConfigCommand::Show { json } => config::show(&config::effective()?, *json, out).map(|()| 0),
        ConfigCommand::Check => config::check(&config::effective()?, out),
        ConfigCommand::Set { key, value } => {
            let path = config::config_path(&|name| std::env::var(name).ok())
                .context("no config path: set XDG_CONFIG_HOME or HOME")?;
            config::set(&path, key, value)?;
            writeln!(out, "{key} = {value} (written to {})", path.display())?;
            Ok(0)
        }
    }
}
