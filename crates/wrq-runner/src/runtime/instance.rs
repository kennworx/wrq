//! The runner's instance id: random, made on the first start and kept in the state directory, so
//! it survives a restart. Every resource the runner creates carries it as `wrq.runner`, which
//! tells one runner's resources from another's when both share a host name and a Docker host.

use crate::runner::{Error, Result};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const FILE: &str = "runner-id";
const LENGTH: usize = 16;

/// Read and validate a saved runner identity without creating one.
pub fn read_instance(root: &Path) -> Result<Option<String>> {
    let path = root.join(FILE);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let id = text.trim();
            if id.len() != LENGTH || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(Error::Invalid(format!(
                    "{} must hold {LENGTH} lowercase hex digits; remove it to give the runner a new id",
                    path.display()
                )));
            }
            Ok(Some(id.to_owned()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Read the id kept in `root`, or make and keep a new one.
pub(crate) fn load(root: &Path) -> Result<String> {
    read_instance(root)?.map_or_else(|| create(root, &root.join(FILE)), Ok)
}

pub(crate) fn random_id() -> Result<String> {
    let mut bytes = [0_u8; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:016x}", u64::from_le_bytes(bytes)))
}

fn create(root: &Path, path: &Path) -> Result<String> {
    let id = random_id()?;
    let temporary = path.with_extension("new");
    let mut file = fs::File::create(&temporary)?;
    file.write_all(id.as_bytes())?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    fs::File::open(root)?.sync_all()?;
    Ok(id)
}
