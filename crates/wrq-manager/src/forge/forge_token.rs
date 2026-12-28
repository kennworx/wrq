//! Read a private API token without exposing it in diagnostics.
use anyhow::{Context, Result};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(crate) fn read(path: &Path, forge: &str) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("cannot open {forge} token file"))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("cannot inspect {forge} token file"))?;
    anyhow::ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o600,
        "{forge} token file must be a regular file with mode 600"
    );
    let mut token = String::new();
    file.read_to_string(&mut token)
        .with_context(|| format!("cannot read {forge} token file"))?;
    let token = token.trim().to_owned();
    anyhow::ensure!(!token.is_empty(), "{forge} token file is empty");
    Ok(token)
}
