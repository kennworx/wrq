//! Cache parsed system trust anchors in an atomically replaced SQLite database.
//! A stale or damaged cache always falls back to the system store.
use rusqlite::params;
use rustls::{
    pki_types::{Der, TrustAnchor},
    RootCertStore,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const MAX_AGE: Duration = Duration::from_hours(24);
const MAX_BYTES: u64 = 8 * 1024 * 1024;

fn checksum(roots: &RootCertStore) -> [u8; 32] {
    let mut hash = Sha256::new();
    for anchor in &roots.roots {
        for field in [
            Some(anchor.subject.as_ref()),
            Some(anchor.subject_public_key_info.as_ref()),
            anchor.name_constraints.as_deref(),
        ] {
            match field {
                None => hash.update(u64::MAX.to_le_bytes()),
                Some(bytes) => {
                    hash.update((bytes.len() as u64).to_le_bytes());
                    hash.update(bytes);
                }
            }
        }
    }
    hash.finalize().into()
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
    Some(base.join("wrq").join("tls-roots.sqlite"))
}

fn read(path: &Path) -> Option<RootCertStore> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file()
        || metadata.len() > MAX_BYTES
        || SystemTime::now()
            .duration_since(metadata.modified().ok()?)
            .ok()?
            >= MAX_AGE
    {
        return None;
    }
    let db = wrq_runner::snapshot_db::open(path).ok()?;
    let expected: Vec<u8> = db
        .query_row("SELECT digest FROM integrity", [], |row| row.get(0))
        .ok()?;
    let mut statement = db
        .prepare("SELECT subject,spki,constraints_der FROM anchors ORDER BY ordinal")
        .ok()?;
    let anchors = statement
        .query_map([], |row| {
            Ok(TrustAnchor {
                subject: Der::from(row.get::<_, Vec<u8>>(0)?),
                subject_public_key_info: Der::from(row.get::<_, Vec<u8>>(1)?),
                name_constraints: row.get::<_, Option<Vec<u8>>>(2)?.map(Der::from),
            })
        })
        .ok()?;
    let roots = RootCertStore {
        roots: anchors.collect::<rusqlite::Result<_>>().ok()?,
    };
    (!roots.is_empty() && expected == checksum(&roots)).then_some(roots)
}

fn write(path: &Path, roots: &RootCertStore) -> Option<()> {
    if roots.is_empty() {
        return None;
    }
    fs::create_dir_all(path.parent()?).ok()?;
    wrq_runner::snapshot_db::publish(path, |db| {
        let page_size = db.query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0))?;
        let limit = MAX_BYTES.cast_signed() / page_size;
        db.execute_batch(&format!(
            "PRAGMA max_page_count={limit};
             CREATE TABLE integrity(digest BLOB NOT NULL) STRICT;
             CREATE TABLE anchors(ordinal INTEGER PRIMARY KEY, subject BLOB NOT NULL,
                spki BLOB NOT NULL, constraints_der BLOB) STRICT;"
        ))?;
        let mut insert =
            db.prepare("INSERT INTO anchors(subject,spki,constraints_der) VALUES (?1,?2,?3)")?;
        for anchor in &roots.roots {
            insert.execute(params![
                anchor.subject.as_ref(),
                anchor.subject_public_key_info.as_ref(),
                anchor.name_constraints.as_deref()
            ])?;
        }
        db.execute("INSERT INTO integrity VALUES (?1)", [checksum(roots)])?;
        Ok(())
    })
    .ok()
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
