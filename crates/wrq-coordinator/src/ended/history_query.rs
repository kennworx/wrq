//! Reading the run history: a key's runs with filters, each flagged comparable or not against a
//! reference, and one run's level series on demand. The HTTP routes and `wrq tla runs` and
//! `wrq tla series` all ask the coordinator for the same two verbs.
#![allow(
    missing_docs,
    reason = "the answers' fields are documented on the types"
)]
use crate::{Coordinator, Request, Response, RunEntry, RunKey, Store};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use wrq_runner::LevelRecord;

/// Which runs of one key to list. Every filter left out keeps all runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunQuery {
    /// The configuration whose runs are listed.
    pub key: RunKey,
    /// Keep the runs that ended with this outcome (`passed`, `unexpected`, `timeout`, `paused`, `at_cap`, ...).
    #[serde(default)]
    pub outcome: Option<String>,
    /// Keep the complete runs (the engine finished), or only the partial ones.
    #[serde(default)]
    pub complete: Option<bool>,
    /// Keep the runs of this engine (`tlx`, `tlc`, ...).
    #[serde(default)]
    pub engine: Option<String>,
    /// The reference: the spec hash runs are compared with. Without it or a configuration hash
    /// the newest run is the reference.
    #[serde(default)]
    pub spec_hash: Option<String>,
    /// The reference's configuration hash.
    #[serde(default)]
    pub config_hash: Option<String>,
    /// Keep the runs comparable with the reference, or only those that are not.
    #[serde(default)]
    pub comparable: Option<bool>,
}

/// The hashes runs are compared with; a hash left out is not compared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub spec_hash: Option<String>,
    pub config_hash: Option<String>,
}

/// A listed run: its entry, and whether its curves can be compared with the reference's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunView {
    #[serde(flatten)]
    pub entry: RunEntry,
    /// The spec and the configuration hash equal the reference's.
    pub comparable: bool,
}

/// The runs of a key that passed the filters, newest first, and the reference they were
/// compared with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunList {
    pub key: RunKey,
    pub reference: Reference,
    pub runs: Vec<RunView>,
}

/// A run's level series as the store holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunSeries {
    pub run: String,
    pub series: Vec<LevelRecord>,
}

/// The store has no series for the run: it is unknown, or retention evicted its series.
#[derive(Debug, thiserror::Error)]
#[error("no series stored for run {0}")]
pub(crate) struct NoSuchRun(pub String);

/// The reference of `query`, falling back to the newest of `runs`.
fn reference_of(query: &RunQuery, runs: &[RunEntry]) -> Reference {
    if query.spec_hash.is_some() || query.config_hash.is_some() {
        return Reference {
            spec_hash: query.spec_hash.clone(),
            config_hash: query.config_hash.clone(),
        };
    }
    runs.first()
        .map_or_else(Reference::default, |newest| Reference {
            spec_hash: newest.spec_hash.clone(),
            config_hash: newest.config_hash.clone(),
        })
}

impl Reference {
    fn accepts(&self, entry: &RunEntry) -> bool {
        let same = |reference: &Option<String>, hash: &Option<String>| {
            reference.is_none() || reference == hash
        };
        same(&self.spec_hash, &entry.spec_hash) && same(&self.config_hash, &entry.config_hash)
    }
}

/// The runs of a key as `query` filters them; `runs` come newest first.
pub(crate) fn list(query: &RunQuery, runs: Vec<RunEntry>) -> RunList {
    let reference = reference_of(query, &runs);
    let runs = runs
        .into_iter()
        .filter(|entry| {
            query
                .outcome
                .as_deref()
                .is_none_or(|name| crate::http_views::outcome_counted(&entry.outcome) == name)
                && query
                    .complete
                    .is_none_or(|complete| entry.complete == complete)
                && query
                    .engine
                    .as_ref()
                    .is_none_or(|engine| &entry.engine == engine)
        })
        .map(|entry| RunView {
            comparable: reference.accepts(&entry),
            entry,
        })
        .filter(|view| query.comparable.is_none_or(|keep| view.comparable == keep))
        .collect();
    RunList {
        key: query.key.clone(),
        reference,
        runs,
    }
}

impl<S: Store> Coordinator<S> {
    /// The `runs` verb, a key's runs filtered and flagged, and the `series` verb, one run's
    /// series read only when asked for.
    pub(crate) fn read_history(&self, request: &Request) -> Result<Response> {
        let mut reply = Response {
            version: request.version,
            ..Response::default()
        };
        if request.verb == "runs" {
            let query = request.runs.as_ref().context("runs requires a query")?;
            reply.runs = Some(list(query, self.store.runs(&query.key)?));
        } else {
            let run = request.id.as_ref().context("series requires a run id")?;
            let series = self
                .store
                .run_series(run)?
                .ok_or_else(|| NoSuchRun(run.clone()))?;
            reply.series = Some(RunSeries {
                run: run.clone(),
                series,
            });
        }
        Ok(reply)
    }
}
