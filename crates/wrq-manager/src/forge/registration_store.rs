//! Private manager files for runner credentials. A stable per-key lock serializes changes
//! across atomic record replacements, including concurrent creation of the directory.

use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(super) fn lock(dir: &Path, key: &str) -> Result<File> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = dir.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o7777 == 0o700,
        "runner registration directory must be private"
    );
    // Never lock the record inode itself: atomic replacement would release the exclusion.
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(format!("{key}.lock")))?;
    file.lock()?;
    Ok(file)
}

pub(super) fn load<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open runner registration"),
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o600,
        "runner registration must be a regular file with mode 600"
    );
    serde_json::from_reader(BufReader::new(file))
        .map(Some)
        .map_err(|_decode| anyhow::anyhow!("invalid runner registration"))
}

pub(super) fn save(path: &Path, record: &impl Serialize) -> Result<()> {
    let directory = path.parent().context("missing registration directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o600))?;
    {
        let mut writer = BufWriter::new(&mut temp);
        serde_json::to_writer(&mut writer, record)?;
        writer.flush()?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}
