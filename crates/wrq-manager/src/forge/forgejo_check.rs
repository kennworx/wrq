//! `wrq forgejo check`: read the two Forgejo secrets as the poll and the one-job do, ask the
//! instance whether the API token is accepted, and, with a `network` configured, whether the
//! instance's name answers there, so the owner verifies all without a job.
use crate::forgejo::{probe_instance, read_token, repository_name, MissingRepositoryScope};
use crate::forgejo_registration::Registration;
use anyhow::Result;
use std::io::Write;
use std::path::Path;
use wrq_core::ForgejoConfig;

/// Say, line by line to `out`, which format the registration is and which instance and runner uuid
/// it names, and whether the admin waiting-jobs route accepts the API token (`ok`, or Forgejo's
/// error as it is). With a `network`, also whether the instance's host answers there (see `reach`).
/// A token is never printed. Whether every check passed is the result.
pub fn check(config: &ForgejoConfig, out: &mut impl Write) -> Result<bool> {
    let registration = Registration::read(Path::new(&config.registration_file));
    let registered = match &registration {
        Ok(found) => {
            writeln!(
                out,
                "registration: {} naming instance {} and runner uuid {}",
                found.format, found.instance, found.uuid
            )?;
            true
        }
        Err(error) => {
            writeln!(out, "registration: {error:#}")?;
            false
        }
    };
    let answer = read_token(Path::new(&config.token_file))
        .and_then(|token| probe_instance(&config.api_url, &token));
    let accepted = match answer {
        Ok(()) => {
            writeln!(out, "api: {} accepts the token: ok", config.api_url)?;
            true
        }
        Err(error) => {
            writeln!(out, "api: {error:#}")?;
            false
        }
    };
    // ID 1 need not exist: only the explicit missing-scope refusal changes the check.
    let repository_scope = if accepted {
        let result = repository_name(&config.api_url, 1, Path::new(&config.token_file));
        if result
            .as_ref()
            .is_err_and(|error| error.is::<MissingRepositoryScope>())
        {
            writeln!(out, "api: token lacks read:repository: CI project names rely on one-job logs; add read:repository to the token")?;
            false
        } else {
            true
        }
    } else {
        true
    };
    let reachable = reach(config, registration.as_ref().ok(), out)?;
    Ok(registered && accepted && repository_scope && reachable)
}

/// The host of an address: `git.pve.local` of `https://git.pve.local:3000/api/v1`.
pub(crate) fn instance_host(address: &str) -> &str {
    let authority = address.split_once("://").map_or(address, |(_, rest)| rest);
    let authority = authority.split('/').next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    host.split(':').next().unwrap_or_default()
}

/// With a `network` configured, say whether the host of the registration's address (the one a
/// one-job dials, which need not be the `api_url`'s) answers there, as the one-job that joins the
/// network will find it, and start nothing: a running container on the network has the host
/// as its name or alias (Traefik's, on pve), or the network or the name is missing and Docker's
/// own error or `no such host` is said. It tests the network's DNS only: an `extra_hosts` entry for
/// the host is not looked at. Without a network, nothing is said.
fn reach(
    config: &ForgejoConfig,
    registration: Option<&Registration>,
    out: &mut impl Write,
) -> Result<bool> {
    let Some(network) = &config.network else {
        return Ok(true);
    };
    let Some(registration) = registration else {
        writeln!(out, "reach: no registration to name the host to look for")?;
        return Ok(false);
    };
    let host = instance_host(&registration.instance);
    let answered = wrq_runner::active_engine()
        .ok_or_else(|| anyhow::anyhow!("no container engine socket available"))
        .and_then(|engine| reach_via_engine(engine.as_ref(), network, host));
    let said = match &answered {
        Ok(Some(container)) => {
            format!("{host} answers on network {network} (container {container}): reachable")
        }
        Ok(None) => format!("{host} has no container or alias on network {network}: no such host"),
        Err(error) => format!("network {network}: {error:#}"),
    };
    writeln!(out, "reach: {said}")?;
    Ok(matches!(answered, Ok(Some(_))))
}

/// Checks reachability on `network` directly through the container engine API.
fn reach_via_engine(
    engine: &dyn wrq_runner::ContainerEngine,
    network: &str,
    host: &str,
) -> Result<Option<String>> {
    let bound = std::time::Duration::from_secs(30);
    let networks = engine.list_networks(bound)?;
    let exists = networks.iter().any(|net| {
        net.get("Name").and_then(serde_json::Value::as_str) == Some(network)
            || net.get("Id").and_then(serde_json::Value::as_str) == Some(network)
    });
    if !exists {
        anyhow::bail!("Error response from daemon: No such network: {network}");
    }
    for container in engine.list_containers(false, bound)? {
        let on = container
            .pointer("/NetworkSettings/Networks")
            .and_then(|nets| nets.get(network));
        let Some(on) = on else {
            continue;
        };
        let name = container
            .get("Names")
            .and_then(serde_json::Value::as_array)
            .and_then(|names| names.first())
            .and_then(serde_json::Value::as_str)
            .or_else(|| container.get("Name").and_then(serde_json::Value::as_str))
            .unwrap_or_default()
            .trim_start_matches('/');
        let answers = name.eq_ignore_ascii_case(host)
            || ["Aliases", "DNSNames"]
                .into_iter()
                .filter_map(|key| on.get(key)?.as_array())
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .any(|alias| alias.eq_ignore_ascii_case(host));
        if answers {
            return Ok(Some(name.to_owned()));
        }
    }
    Ok(None)
}
