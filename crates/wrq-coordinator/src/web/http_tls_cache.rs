//! A short-lived cache of parsed trust anchors; the system store remains authoritative.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rustls::{
    pki_types::{Der, TrustAnchor},
    RootCertStore,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const MAX_AGE: Duration = Duration::from_hours(24);
const MAX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Anchor {
    subject: String,
    spki: String,
    constraints: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u8,
    anchors: Vec<Anchor>,
    checksum: String,
}

pub(crate) fn cache_path() -> Option<PathBuf> {
    // Explicit certificate overrides must never use another store's cached anchors.
    if std::env::var_os("SSL_CERT_FILE").is_some() || std::env::var_os("SSL_CERT_DIR").is_some() {
        return None;
    }
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|p| Path::new(p).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            let home = PathBuf::from(std::env::var_os("HOME")?);
            #[cfg(target_os = "macos")]
            let base = home.join("Library/Caches");
            #[cfg(not(target_os = "macos"))]
            let base = home.join(".cache");
            Some(base)
        })?;
    Some(base.join("wrq").join("tls-roots-v1.json"))
}

fn decode(cache: Cache) -> Option<RootCertStore> {
    if cache.version != 1 || cache.anchors.is_empty() {
        return None;
    }
    let encoded = serde_json::to_vec(&cache.anchors).ok()?;
    if STANDARD.encode(Sha256::digest(encoded)) != cache.checksum {
        return None;
    }
    let mut roots = Vec::with_capacity(cache.anchors.len());
    for anchor in cache.anchors {
        roots.push(TrustAnchor {
            subject: Der::from(STANDARD.decode(anchor.subject).ok()?),
            subject_public_key_info: Der::from(STANDARD.decode(anchor.spki).ok()?),
            name_constraints: anchor
                .constraints
                .map(|s| STANDARD.decode(s).map(Der::from))
                .transpose()
                .ok()?,
        });
    }
    Some(RootCertStore { roots })
}

fn read(path: &Path) -> Option<RootCertStore> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.len() > MAX_BYTES
        || SystemTime::now()
            .duration_since(metadata.modified().ok()?)
            .ok()?
            >= MAX_AGE
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_BYTES {
        return None;
    }
    decode(serde_json::from_slice(&bytes).ok()?)
}

fn write(path: &Path, roots: &RootCertStore) -> Option<()> {
    if roots.is_empty() {
        return None;
    }
    let anchors: Vec<Anchor> = roots
        .roots
        .iter()
        .map(|a| Anchor {
            subject: STANDARD.encode(a.subject.as_ref()),
            spki: STANDARD.encode(a.subject_public_key_info.as_ref()),
            constraints: a
                .name_constraints
                .as_ref()
                .map(|v| STANDARD.encode(v.as_ref())),
        })
        .collect();
    let checksum = STANDARD.encode(Sha256::digest(serde_json::to_vec(&anchors).ok()?));
    let bytes = serde_json::to_vec(&Cache {
        version: 1,
        anchors,
        checksum,
    })
    .ok()?;
    if u64::try_from(bytes.len()).ok()? > MAX_BYTES {
        return None;
    }
    fs::create_dir_all(path.parent()?).ok()?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp).ok()?;
    let result = (|| {
        file.write_all(&bytes).ok()?;
        fs::rename(&temp, path).ok()?;
        Some(())
    })();
    if result.is_none() {
        let _removed = fs::remove_file(temp);
    }
    result
}

pub(crate) fn load_roots(
    path: Option<&Path>,
    load: impl FnOnce() -> RootCertStore,
) -> RootCertStore {
    if let Some(roots) = path.and_then(read) {
        return roots;
    }
    let roots = load();
    if let Some(path) = path {
        let _written = write(path, &roots);
    }
    roots
}
