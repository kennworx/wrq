//! Order active, pending and projected rows before rendering either HTTP jobs list.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Context as _, Result};
use rusqlite::{params, types::Value, Connection};
use wrq_runner::Phase;

use crate::{ended_read, jobs::ListSnapshot, Job, Request};

pub(crate) struct Entry {
    pub(crate) id: String,
    phase: u8,
    time: u64,
    /// Only active, not-yet-durable, and pending jobs use the full record.
    pub(crate) job: Option<Arc<Job>>,
    pub(crate) pending: bool,
}

impl Entry {
    fn legacy(job: Arc<Job>, filter: Filter<'_>) -> Self {
        let phase = match job.phase {
            Phase::Queued => 0,
            Phase::Running => 1,
            Phase::Stopping => 2,
            Phase::Paused => 3,
            Phase::Ended => 4,
        };
        let time = if phase == 4 {
            job.ended_ms.unwrap_or(job.submitted_ms)
        } else {
            match filter {
                Filter::Client(request) => job.submitted_in(request.worktree.as_deref()),
                Filter::Page(_) => job.submitted_ms,
            }
        };
        Self {
            id: job.id.clone(),
            phase,
            time,
            job: Some(job),
            pending: false,
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.phase == 4
    }

    fn order(&self) -> (u8, Reverse<u64>, &str) {
        (self.phase, Reverse(self.time), &self.id)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Filter<'a> {
    Client(&'a Request),
    Page(&'a BTreeMap<String, String>),
}

impl<'a> Filter<'a> {
    fn page(self, key: &str) -> Option<&'a str> {
        match self {
            Self::Client(_) => None,
            Self::Page(query) => query.get(key).map(String::as_str),
        }
    }

    fn id(self) -> Option<&'a str> {
        match self {
            Self::Client(request) => request.id.as_deref(),
            Self::Page(_) => None,
        }
    }

    fn matches(self, job: &Job) -> Result<bool> {
        if let Self::Client(request) = self {
            return Ok(self.id().is_none_or(|id| id == job.id)
                && request.worktree.as_deref().is_none_or(|tree| {
                    tree == job.source.worktree
                        || job.references.iter().any(|r| r.source.worktree == tree)
                }));
        }
        if self
            .page("project")
            .is_some_and(|project| project != job.source.project)
            || self
                .page("worktree")
                .is_some_and(|tree| tree != job.source.worktree)
            || self.page("outcome").is_some_and(|outcome| {
                Some(outcome) != job.outcome.as_ref().map(crate::http_views::outcome)
            })
        {
            return Ok(false);
        }
        Ok(match self.page("kind") {
            Some(kind) => {
                wrq_core::JobFile::parse_saved(&job.job_file)?
                    .kind(&job.name)?
                    .as_str()
                    == kind
            }
            None => true,
        })
    }
}

/// A missing cursor is distinct from a valid cursor after the last row. The caller
/// renders the selected rows before releasing the read transaction.
pub(crate) fn rows(
    db: &Connection,
    snapshot: &ListSnapshot,
    filter: Filter<'_>,
    before: Option<&str>,
    limit: usize,
) -> Result<Option<Vec<Entry>>> {
    let id = filter.id();
    let mut shadowed = BTreeSet::new();
    let mut rows = Vec::new();
    for job in snapshot.http_jobs() {
        shadowed.insert(job.id.as_str());
        if filter.matches(job)? {
            rows.push(Entry::legacy(Arc::clone(job), filter));
        }
    }
    for key in ended_read::pending(db)?
        .into_iter()
        .filter(|key| !shadowed.contains(key.as_str()) && id.is_none_or(|id| id == key))
    {
        let job = ended_read::legacy(db, &key)?;
        if filter.matches(&job)? {
            rows.push(Entry {
                pending: true,
                ..Entry::legacy(Arc::new(job), filter)
            });
        }
    }
    let cursor = if let Some(key) = before {
        if let Some(index) = rows.iter().position(|row| row.id == key) {
            Some(rows.swap_remove(index))
        } else if id.is_none_or(|id| id == key) {
            let Some(entry) = ready(db, filter, Some(key), None, 1, &shadowed)?.pop() else {
                return Ok(None);
            };
            Some(entry)
        } else {
            return Ok(None);
        }
    } else {
        None
    };
    if let Some(cursor) = &cursor {
        rows.retain(|entry| entry.order() > cursor.order());
    }
    rows.extend(ready(
        db,
        filter,
        id,
        cursor.as_ref().filter(|row| row.ended()),
        limit,
        &shadowed,
    )?);
    rows.sort_unstable_by(|a, b| a.order().cmp(&b.order()));
    rows.truncate(limit);
    Ok(Some(rows))
}

fn ready(
    db: &Connection,
    filter: Filter<'_>,
    id: Option<&str>,
    cursor: Option<&Entry>,
    limit: usize,
    shadowed: &BTreeSet<&str>,
) -> Result<Vec<Entry>> {
    let key = if id.is_some() { "AND k.job_id=?1" } else { "" };
    let after = if cursor.is_some() {
        "AND k.cursor_ms<=?3"
    } else {
        ""
    };
    let (tree, references) = match filter {
        Filter::Client(request) => (request.worktree.as_deref(), "OR EXISTS (SELECT 1 FROM ended_job_references r WHERE r.worktree=?2 AND r.job_id=k.job_id)"),
        Filter::Page(_) => (filter.page("worktree"), ""),
    };
    let (project, kind, outcome) = (
        filter.page("project"),
        filter.page("kind"),
        filter.page("outcome"),
    );
    // No parent-row lookup for an unfiltered page's cursor walk.
    let parent = if project.is_some() || kind.is_some() || outcome.is_some() {
        "AND EXISTS (SELECT 1 FROM ended_jobs e WHERE e.id=k.job_id
           AND (?5 IS NULL OR e.project=?5) AND (?6 IS NULL OR e.kind=?6) AND (?7 IS NULL OR e.outcome=?7))"
    } else {
        "AND ?5 IS NULL AND ?6 IS NULL AND ?7 IS NULL"
    };
    // The projection refresh trigger publishes a cursor only with a checksum.
    let mut statement = db.prepare_cached(&format!(
        "SELECT k.job_id,k.cursor_ms AS time FROM ended_job_keys k
         WHERE k.cursor_ms IS NOT NULL {key} {after}
         AND (?2 IS NULL OR k.worktree=?2 {references}) {parent}
         AND (?3 IS NULL OR k.cursor_ms<?3 OR (k.cursor_ms=?3 AND k.job_id>?4))
         ORDER BY k.cursor_ms DESC,k.job_id"
    ))?;
    let time = cursor.map_or(Value::Null, |row| {
        crate::ended_projection::integer(row.time)
    });
    let mut selected = Vec::new();
    let mut rows = statement.query(params![
        id,
        tree,
        time,
        cursor.map(|row| row.id.as_str()),
        project,
        kind,
        outcome
    ])?;
    while selected.len() < limit {
        let Some(row) = rows.next()? else { break };
        let id: String = row.get("job_id")?;
        if !shadowed.contains(id.as_str()) {
            selected.push(Entry {
                id,
                phase: 4,
                time: ended_read::unsigned(row, "time")?.context("missing cursor time")?,
                job: None,
                pending: false,
            });
        }
    }
    Ok(selected)
}
