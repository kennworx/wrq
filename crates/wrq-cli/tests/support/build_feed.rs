use std::{collections::BTreeMap, path::Path};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Line {
    pub sequence: usize,
    pub service: String,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Feed {
    pub lines: Vec<Line>,
    pub cursors: BTreeMap<String, u64>,
}

pub(super) fn read(path: &Path) -> Feed {
    wrq_runner::snapshot_db::load(path, |db| {
        let lines = db
            .prepare("SELECT sequence,service,text FROM line ORDER BY sequence")?
            .query_map([], |row| {
                Ok(Line {
                    sequence: row.get(0)?,
                    service: row.get(1)?,
                    text: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let cursors = db
            .prepare("SELECT generation,cursor FROM generation")?
            .query_map([], |row| {
                Ok((row.get(0)?, row.get::<_, i64>(1)?.cast_unsigned()))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Feed { lines, cursors })
    })
    .unwrap()
}
