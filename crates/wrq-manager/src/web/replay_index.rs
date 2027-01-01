//! Cursor index for retained attempts. Open the source before lookup so expiry wins.
//! Short, independently replaced image-build tails are read from their pinned snapshot.
use crate::http_logs::LogSource;
use anyhow::{anyhow, Result};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use wrq_runner::LogLine;

const MAX_INDEXED_FILE_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 32;

#[derive(PartialEq, Eq)]
struct Version {
    attempts: PathBuf,
    id: String,
    stamp: (u64, u64),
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
    fn lookup(
        &self,
        attempts: &std::path::Path,
        id: &str,
        stamp: (u64, u64),
    ) -> Result<Option<Arc<Index>>> {
        let indexes = self
            .0
            .lock()
            .map_err(|_| anyhow!("replay index lock poisoned"))?;
        Ok(indexes
            .iter()
            .find(|(key, _)| key.stamp == stamp && key.id == id && key.attempts == attempts)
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
        let LogSource::Db {
            attempts,
            id,
            version,
        } = &file
        else {
            let mut done = false;
            crate::http_logs::scan_reusing(&file, |_, line| {
                if !done && line.sequence >= seq {
                    done = visit(line)?;
                }
                Ok(())
            })?;
            return Ok(());
        };
        if let Some(index) = self.lookup(attempts, id, *version)? {
            if index.visit(seq, &mut visit)? {
                return Ok(());
            }
        }
        // The attempt stamp contains a record count, not a byte size. Bound decoded records.
        let mut lines = Vec::new();
        let mut bytes = 0usize;
        let mut last = 0;
        let mut done = false;
        crate::http_logs::scan_reusing(&file, |_, line| {
            bytes =
                bytes.saturating_add(size_of::<LogLine>() + line.service.len() + line.text.len());
            if bytes <= MAX_INDEXED_FILE_BYTES {
                lines.push(line.clone());
            }
            last = last.max(line.sequence);
            if !done && line.sequence >= seq {
                done = visit(line)?;
            }
            Ok(())
        })?;
        let index = if bytes <= MAX_INDEXED_FILE_BYTES {
            let ordered = lines.is_sorted_by_key(|line| line.sequence);
            Index::Records { lines, ordered }
        } else {
            Index::Tail(last)
        };
        let LogSource::Db {
            attempts,
            id,
            version: stamp,
        } = file
        else {
            unreachable!()
        };
        self.remember(
            Version {
                attempts,
                id,
                stamp,
            },
            Arc::new(index),
        )
    }
}

#[cfg(test)]
#[path = "tests/replay_index_tests.rs"]
mod tests;
