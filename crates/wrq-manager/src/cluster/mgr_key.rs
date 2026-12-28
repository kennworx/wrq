//! Private mgr identity files. Neither paths nor key bytes enter diagnostics.
use iroh_base::SecretKey;
use std::{
    fs::{File, OpenOptions, Permissions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
use zeroize::Zeroizing;

pub(crate) fn load(path: &Path, create: bool) -> io::Result<SecretKey> {
    match read(path) {
        Err(error) if create && error.kind() == ErrorKind::NotFound => create_key(path),
        result => result,
    }
}

fn read(path: &Path) -> io::Result<SecretKey> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o7777 != 0o600 {
        return Err(io::Error::other(
            "mgr key file must be a regular file with mode 0600",
        ));
    }
    let mut bytes = Zeroizing::new(Vec::with_capacity(33));
    file.take(33).read_to_end(&mut bytes)?;
    let seed = <&[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_error| io::Error::other("invalid mgr key file: expected 32 bytes"))?;
    Ok(SecretKey::from_bytes(seed))
}

fn create_key(path: &Path) -> io::Result<SecretKey> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let key = SecretKey::generate();
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    temp.write_all(&*Zeroizing::new(key.to_bytes()))?;
    temp.as_file().sync_all()?;
    // Publish only the complete key, without replacing the identity of a concurrent start.
    match temp.persist_noclobber(path) {
        Ok(_) => {
            File::open(parent)?.sync_all()?;
            Ok(key)
        }
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => read(path),
        Err(error) => Err(error.error),
    }
}

#[cfg(test)]
#[path = "tests/mgr_key_tests.rs"]
mod tests;
