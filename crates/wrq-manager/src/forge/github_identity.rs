//! Convert the official Runner.Listener files at the process boundary. Neither a
//! `.runner` document nor an archive is the manager's persistence format.

use crate::forgejo_job::SecretBytes;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{params, Connection};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    agent_id: u64,
    agent_name: String,
    pool_id: u64,
    git_hub_url: String,
    #[serde(default)]
    ephemeral: bool,
    #[serde(skip_serializing_if = "Option::is_none", alias = "IsHostedServer")]
    is_hosted_server: Option<bool>,
    #[serde(default)]
    skip_session_recover: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pool_name: Option<String>,
    #[serde(default)]
    disable_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    work_folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    monitor_socket_address: Option<String>,
    #[serde(default)]
    use_v2_flow: bool,
    #[serde(default)]
    use_runner_admin_flow: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    server_url_v2: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Credentials {
    scheme: String,
    data: OAuth,
}

// The runner's CredentialData.Data is a string dictionary, including the flags.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OAuth {
    client_id: String,
    authorization_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    require_fips_cryptography: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    enable_auth_migration_by_default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    authorization_url_v2: Option<String>,
}

fn oauth_flag(value: Option<&str>) -> Result<Option<bool>> {
    match value {
        None => Ok(None),
        Some(value) if value.eq_ignore_ascii_case("true") => Ok(Some(true)),
        Some(value) if value.eq_ignore_ascii_case("false") => Ok(Some(false)),
        Some(_) => anyhow::bail!("invalid GitHub OAuth flag"),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Key {
    d: String,
    dp: String,
    dq: String,
    exponent: String,
    inverse_q: String,
    modulus: String,
    p: String,
    q: String,
}

pub(in crate::forge) struct Runner {
    settings: Settings,
    credentials: Credentials,
    key: Key,
    migrated_settings: Option<Settings>,
    migrated_credentials: Option<Credentials>,
}

fn file<T: DeserializeOwned>(root: &Path, file: &str) -> Result<Option<T>> {
    let mut input = match fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(file))
    {
        Err(e) if file.ends_with("_migrated") && e.kind() == ErrorKind::NotFound => {
            return Ok(None)
        }
        result => result.with_context(|| format!("cannot open GitHub runner {file}"))?,
    };
    ensure!(input.metadata()?.is_file(), "invalid GitHub runner {file}");
    let mut data = Vec::new();
    input.read_to_end(&mut data)?;
    // Runner's IOUtil.SaveObject writes UTF-8 with a byte order mark.
    serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))
        .map(Some)
        .map_err(|_| anyhow::anyhow!("invalid GitHub runner {file}"))
}

impl Runner {
    pub(in crate::forge) fn read(root: &Path, name: &str, group: u64, url: &str) -> Result<Self> {
        let runner = Self {
            settings: file(root, ".runner")?.context("missing GitHub settings")?,
            credentials: file(root, ".credentials")?.context("missing GitHub credentials")?,
            key: file(root, ".credentials_rsaparams")?.context("missing GitHub key")?,
            migrated_settings: file(root, ".runner_migrated")?,
            migrated_credentials: file(root, ".credentials_migrated")?,
        };
        for settings in std::iter::once(&runner.settings).chain(&runner.migrated_settings) {
            ensure!(
                settings.agent_id != 0
                    && settings.agent_id == runner.settings.agent_id
                    && settings.agent_name == name
                    && settings.pool_id == group
                    && settings.git_hub_url == url
                    && !settings.ephemeral,
                "unexpected configured GitHub runner identity"
            );
        }
        Ok(runner)
    }

    pub(in crate::forge) fn identity(&self) -> (u64, &str) {
        (self.settings.agent_id, &self.settings.agent_name)
    }

    pub(in crate::forge) fn secret(&self) -> Result<SecretBytes> {
        fn append(
            archive: &mut tar::Builder<Vec<u8>>,
            file: &str,
            value: &impl Serialize,
        ) -> Result<()> {
            let data = serde_json::to_vec(value)?;
            let mut header = tar::Header::new_ustar();
            header.set_mode(0o600);
            header.set_size(data.len() as u64);
            archive.append_data(&mut header, file, data.as_slice())?;
            Ok(())
        }
        let mut archive = tar::Builder::new(Vec::new());
        append(&mut archive, ".runner", &self.settings)?;
        append(&mut archive, ".credentials", &self.credentials)?;
        append(&mut archive, ".credentials_rsaparams", &self.key)?;
        if let Some(settings) = &self.migrated_settings {
            append(&mut archive, ".runner_migrated", settings)?;
        }
        if let Some(credentials) = &self.migrated_credentials {
            append(&mut archive, ".credentials_migrated", credentials)?;
        }
        Ok(SecretBytes(archive.into_inner()?))
    }

    pub(super) fn insert(&self, db: &Connection, entry: i64) -> Result<()> {
        for (migrated, s) in std::iter::once(&self.settings)
            .chain(&self.migrated_settings)
            .enumerate()
        {
            db.execute(
                "INSERT INTO github_settings VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                params![
                    entry,
                    migrated,
                    s.pool_id.cast_signed(),
                    s.git_hub_url,
                    s.is_hosted_server,
                    s.skip_session_recover,
                    s.pool_name,
                    s.disable_update,
                    s.server_url,
                    s.work_folder,
                    s.monitor_socket_address,
                    s.use_v2_flow,
                    s.use_runner_admin_flow,
                    s.server_url_v2
                ],
            )?;
        }
        for (migrated, c) in std::iter::once(&self.credentials)
            .chain(&self.migrated_credentials)
            .enumerate()
        {
            db.execute(
                "INSERT INTO github_credentials VALUES (?,?,?,?,?,?,?,?)",
                params![
                    entry,
                    migrated,
                    c.scheme,
                    c.data.client_id,
                    c.data.authorization_url,
                    oauth_flag(c.data.require_fips_cryptography.as_deref())?,
                    oauth_flag(c.data.enable_auth_migration_by_default.as_deref())?,
                    c.data.authorization_url_v2
                ],
            )?;
        }
        let k = &self.key;
        let part = |value: &str| {
            STANDARD
                .decode(value)
                .map_err(|_| anyhow::anyhow!("invalid GitHub key"))
        };
        db.execute(
            "INSERT INTO github_key VALUES (?,?,?,?,?,?,?,?,?,?,?)",
            params![
                entry,
                part(&k.d)?,
                part(&k.dp)?,
                part(&k.dq)?,
                part(&k.exponent)?,
                part(&k.inverse_q)?,
                part(&k.modulus)?,
                part(&k.p)?,
                part(&k.q)?,
                self.migrated_settings.is_some(),
                self.migrated_credentials.is_some()
            ],
        )?;
        Ok(())
    }

    pub(super) fn load(db: &Connection, entry: i64, id: u64, name: String) -> Result<Self> {
        let settings = |migrated: bool, agent_name: String| {
            db.query_row(
            "SELECT pool_id,github_url,is_hosted_server,skip_session_recover,pool_name,disable_update,
                    server_url,work_folder,monitor_socket_address,use_v2_flow,use_runner_admin_flow,server_url_v2
             FROM github_settings WHERE registration=? AND migrated=?", params![entry, migrated],
            |row| Ok(Settings {
                agent_id: id, agent_name, ephemeral: false, pool_id: row.get::<_, i64>(0)?.cast_unsigned(),
                git_hub_url: row.get(1)?, is_hosted_server: row.get(2)?, skip_session_recover: row.get(3)?,
                pool_name: row.get(4)?, disable_update: row.get(5)?, server_url: row.get(6)?,
                work_folder: row.get(7)?, monitor_socket_address: row.get(8)?, use_v2_flow: row.get(9)?,
                use_runner_admin_flow: row.get(10)?, server_url_v2: row.get(11)?,
            }))
        };
        let credentials = |migrated: bool| {
            db.query_row(
                "SELECT scheme, client_id, authorization_url, require_fips_cryptography,
                    enable_auth_migration_by_default, authorization_url_v2
             FROM github_credentials WHERE registration=? AND migrated=?",
                params![entry, migrated],
                |row| {
                    Ok(Credentials {
                        scheme: row.get(0)?,
                        data: OAuth {
                            client_id: row.get(1)?,
                            authorization_url: row.get(2)?,
                            require_fips_cryptography: row
                                .get::<_, Option<bool>>(3)?
                                .map(|value| if value { "True" } else { "False" }.to_owned()),
                            enable_auth_migration_by_default: row
                                .get::<_, Option<bool>>(4)?
                                .map(|value| value.to_string()),
                            authorization_url_v2: row.get(5)?,
                        },
                    })
                },
            )
        };
        let (key, has_settings, has_credentials) = db.query_row(
            "SELECT d,dp,dq,exponent,inverse_q,modulus,p,q,migrated_settings,migrated_credentials
             FROM github_key WHERE registration=?",
            [entry],
            |row| {
                let part = |i: usize| -> rusqlite::Result<String> {
                    Ok(STANDARD.encode(row.get_ref(i)?.as_blob()?))
                };
                Ok((
                    Key {
                        d: part(0)?,
                        dp: part(1)?,
                        dq: part(2)?,
                        exponent: part(3)?,
                        inverse_q: part(4)?,
                        modulus: part(5)?,
                        p: part(6)?,
                        q: part(7)?,
                    },
                    row.get::<_, bool>(8)?,
                    row.get::<_, bool>(9)?,
                ))
            },
        )?;
        Ok(Self {
            migrated_settings: has_settings
                .then(|| settings(true, name.clone()))
                .transpose()?,
            migrated_credentials: has_credentials.then(|| credentials(true)).transpose()?,
            settings: settings(false, name)?,
            credentials: credentials(false)?,
            key,
        })
    }
}
