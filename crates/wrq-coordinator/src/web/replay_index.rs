//! Cursor index for an immutable retained attempt file. The caller opens the current file first:
//! a cached index cannot hide its replacement, expiry or removal.
use crate::http_logs::LogSource;
use anyhow::{anyhow, Result};
use std::{
    collections::VecDeque,
    os::unix::fs::MetadataExt as _,
    sync::{Arc, Mutex},
};
use wrq_runner::LogLine;

const MAX_INDEXED_FILE_BYTES: u64 = 1024 * 1024;
const MAX_FILES: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    device: u64,
    inode: u64,
    len: u64,
    changed: (i64, i64),
}

impl Version {
    fn of(file: &LogSource) -> Result<Self> {
        match file {
            LogSource::Db { version, .. } => Ok(Self {
                device: 0,
                inode: version.0,
                len: version.1,
                changed: (
                    i64::try_from(version.0).unwrap_or(i64::MAX),
                    i64::try_from(version.1).unwrap_or(i64::MAX),
                ),
            }),
            LogSource::File(file) => {
                let meta = file.metadata()?;
                Ok(Self {
                    device: meta.dev(),
                    inode: meta.ino(),
                    len: meta.len(),
                    changed: (meta.ctime(), meta.ctime_nsec()),
                })
            }
        }
    }
}

enum Index {
    Records { lines: Vec<LogLine>, ordered: bool },
    // A large log needs no decoded records retained to answer a cursor already past its end.
    Tail(u64),
}

impl Index {
    fn visit(&self, seq: u64, visit: &mut impl FnMut(&LogLine) -> Result<bool>) -> Result<bool> {
        match self {
            Self::Records { lines, ordered } => {
                let start = if *ordered {
                    lines.partition_point(|line| line.sequence < seq)
                } else {
                    0
                };
                for line in lines.iter().skip(start).filter(|line| line.sequence >= seq) {
                    if visit(line)? {
                        break;
                    }
                }
                Ok(true)
            }
            Self::Tail(last) => Ok(seq > *last),
        }
    }
}

#[derive(Default)]
pub(crate) struct ReplayIndexes(Mutex<VecDeque<(Version, Arc<Index>)>>);

impl ReplayIndexes {
    fn lookup(&self, version: Version) -> Result<Option<Arc<Index>>> {
        let indexes = self
            .0
            .lock()
            .map_err(|_| anyhow!("replay index lock poisoned"))?;
        Ok(indexes
            .iter()
            .find(|(key, _)| *key == version)
            .map(|(_, index)| Arc::clone(index)))
    }

    fn remember(&self, version: Version, index: Arc<Index>) -> Result<()> {
        let mut indexes = self
            .0
            .lock()
            .map_err(|_| anyhow!("replay index lock poisoned"))?;
        if !indexes.iter().any(|(key, _)| *key == version) {
            if indexes.len() == MAX_FILES {
                indexes.pop_front();
            }
            indexes.push_back((version, index));
        }
        Ok(())
    }

    pub(crate) fn visit(
        &self,
        file: LogSource,
        seq: u64,
        mut visit: impl FnMut(&LogLine) -> Result<bool>,
    ) -> Result<()> {
        let version = Version::of(&file)?;
        if let Some(index) = self.lookup(version)? {
            if index.visit(seq, &mut visit)? {
                return Ok(());
            }
        }
        // Decode and validate outside the cache lock. Unordered legacy records keep their file order.
        if version.len <= MAX_INDEXED_FILE_BYTES {
            let mut lines = Vec::new();
            crate::http_logs::scan_reusing(file, |_, line| {
                lines.push(line.clone());
                Ok(())
            })?;
            let ordered = lines.is_sorted_by_key(|line| line.sequence);
            let index = Arc::new(Index::Records { lines, ordered });
            self.remember(version, Arc::clone(&index))?;
            index.visit(seq, &mut visit)?;
        } else {
            let mut last = 0;
            crate::http_logs::scan_reusing(file, |_, line| {
                last = last.max(line.sequence);
                if line.sequence >= seq {
                    visit(line)?;
                }
                Ok(())
            })?;
            self.remember(version, Arc::new(Index::Tail(last)))?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/replay_index_tests.rs"]
mod tests;
