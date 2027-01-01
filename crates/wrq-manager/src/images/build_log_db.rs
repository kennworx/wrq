//! A job's feed (including its cursors) and optional failure tail are independently published.
//! A tail may still be read after the full feed expires or when its publication failed.
use super::{path, BuildLog, LogLine, Stream};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use std::{fs, io, path::Path};
use wrq_runner::snapshot_db;

fn write_lines(db: &Connection, lines: &[LogLine]) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE line (
            sequence INTEGER PRIMARY KEY CHECK(sequence>0), timestamp_ms INTEGER NOT NULL,
            service TEXT NOT NULL, stream TEXT NOT NULL CHECK(stream IN ('stdout','stderr','marker')),
            text TEXT NOT NULL, newline INTEGER NOT NULL CHECK(newline IN (0,1))
        ) STRICT;"
    )?;
    let mut insert = db.prepare("INSERT INTO line VALUES (?,?,?,?,?,?)")?;
    for line in lines {
        insert.execute(params![
            line.sequence.cast_signed(),
            line.timestamp_ms.cast_signed(),
            line.service,
            crate::http_logs::stream(line.stream),
            line.text,
            line.newline
        ])?;
    }
    Ok(())
}

fn visit_lines(
    db: &Connection,
    count: usize,
    mut visit: impl FnMut(LogLine) -> Result<()>,
) -> Result<()> {
    let mut query = db.prepare(
        "SELECT sequence,timestamp_ms,service,stream,text,newline FROM line ORDER BY sequence",
    )?;
    let mut rows = query.query([])?;
    let mut seen = 0;
    while let Some(row) = rows.next()? {
        let stream = match row.get_ref(3)?.as_str()? {
            "stdout" => Stream::Stdout,
            "stderr" => Stream::Stderr,
            "marker" => Stream::Marker,
            _ => anyhow::bail!("invalid build log stream"),
        };
        let sequence = row.get::<_, i64>(0)?;
        let newline = row.get::<_, i64>(5)?;
        ensure!(
            sequence > 0 && matches!(newline, 0 | 1),
            "invalid build log line"
        );
        visit(LogLine {
            sequence: sequence.cast_unsigned(),
            timestamp_ms: row.get::<_, i64>(1)?.cast_unsigned(),
            service: row.get(2)?,
            stream,
            text: row.get(4)?,
            newline: newline == 1,
        })?;
        seen += 1;
    }
    ensure!(seen == count, "incomplete build log");
    Ok(())
}

impl BuildLog {
    pub(crate) fn read(root: &Path, id: &str) -> Result<Self> {
        let db = match snapshot_db::open(&path(root, id)) {
            Ok(db) => db,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error.into()),
        };
        let (cap, generations_omitted, retention_age_secs, generations, count) = db.query_row(
            "SELECT cap_bytes,generations_omitted,retention_age_secs,generation_count,line_count FROM feed WHERE job=?",
            [id], |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<i64>>(2)?.map(i64::cast_unsigned), row.get::<_, usize>(3)?, row.get(4)?))
        )?;
        let mut query = db.prepare("SELECT generation,cursor FROM generation")?;
        let cursors = query
            .query_map([], |row| {
                Ok((row.get(0)?, row.get::<_, i64>(1)?.cast_unsigned()))
            })?
            .collect::<rusqlite::Result<super::Cursors>>()?;
        ensure!(cursors.len() == generations, "incomplete build log cursors");
        let mut lines = Vec::new();
        visit_lines(&db, count, |line| {
            lines.push(line);
            Ok(())
        })?;
        Ok(Self {
            cursors,
            lines,
            cap,
            generations_omitted,
            retention_age_secs,
            saved_age: retention_age_secs,
        })
    }

    pub(super) fn publish(&self, path: &Path, id: &str) -> Result<()> {
        snapshot_db::publish(path, |db| {
            db.execute_batch(
                "CREATE TABLE feed (
                    job TEXT PRIMARY KEY, cap_bytes INTEGER NOT NULL,
                    generations_omitted INTEGER NOT NULL CHECK(generations_omitted IN (0,1)),
                    retention_age_secs INTEGER, generation_count INTEGER NOT NULL, line_count INTEGER NOT NULL
                ) STRICT;
                CREATE TABLE generation (generation TEXT PRIMARY KEY, cursor INTEGER NOT NULL) STRICT, WITHOUT ROWID;"
            )?;
            db.execute(
                "INSERT INTO feed VALUES (?,?,?,?,?,?)",
                params![
                    id,
                    self.cap,
                    self.generations_omitted,
                    self.retention_age_secs.map(u64::cast_signed),
                    self.cursors.len(),
                    self.lines.len()
                ],
            )?;
            let mut cursor = db.prepare("INSERT INTO generation VALUES (?,?)")?;
            for (key, sequence) in &self.cursors {
                cursor.execute(params![key, sequence.cast_signed()])?;
            }
            write_lines(db, &self.lines)
        })?;
        Ok(())
    }
}

pub(crate) fn save_tail(root: &Path, id: &str, lines: &[LogLine], age: Option<u64>) -> Result<()> {
    let dir = root.join("attempts/image-builds");
    fs::create_dir_all(&dir)?;
    snapshot_db::publish(&dir.join(format!("{id}.job-tail.sqlite")), |db| {
        db.execute_batch("CREATE TABLE failure (job TEXT PRIMARY KEY, retention_age_secs INTEGER, line_count INTEGER NOT NULL) STRICT;")?;
        db.execute(
            "INSERT INTO failure VALUES (?,?,?)",
            params![id, age.map(u64::cast_signed), lines.len()],
        )?;
        write_lines(db, lines)
    })?;
    Ok(())
}

#[derive(Debug)]
pub(crate) struct Tail {
    db: Connection,
    count: usize,
}

impl Tail {
    pub(crate) fn open(attempts: &Path, id: &str) -> Result<Option<Self>> {
        let path = attempts
            .join("image-builds")
            .join(format!("{id}.job-tail.sqlite"));
        let db = match snapshot_db::open(&path) {
            Ok(db) => db,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let count = db.query_row("SELECT line_count FROM failure WHERE job=?", [id], |row| {
            row.get(0)
        })?;
        Ok(Some(Self { db, count }))
    }

    pub(crate) fn visit(&self, mut visit: impl FnMut(u64, &LogLine) -> Result<()>) -> Result<u64> {
        let mut index = 0;
        visit_lines(&self.db, self.count, |line| {
            ensure!(line.sequence == index + 1, "invalid failure tail sequence");
            visit(index, &line)?;
            index += 1;
            Ok(())
        })?;
        Ok(index)
    }
}

pub(super) fn retention_age(dir: &Path, id: &str) -> Result<Option<u64>> {
    for (suffix, query) in [
        (
            "job-build.sqlite",
            "SELECT retention_age_secs FROM feed WHERE job=?",
        ),
        (
            "job-tail.sqlite",
            "SELECT retention_age_secs FROM failure WHERE job=?",
        ),
    ] {
        let path = dir.join(format!("{id}.{suffix}"));
        let db = match snapshot_db::open(&path) {
            Ok(db) => db,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if let Some(age) = db.query_row(query, [id], |row| row.get::<_, Option<i64>>(0))? {
            return Ok(Some(age.cast_unsigned()));
        }
    }
    Ok(None)
}
