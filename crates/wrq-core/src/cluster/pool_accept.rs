//! Host accept lists, independent of the ledger and transport.
use crate::{JobKind, Kind, PoolJob};
use serde::{Deserialize, Serialize};

/// Matches required for placement (`actors` and `branches` support `*` wildcards; all other
/// lists are exact matches). An absent list imposes no restriction; an explicit empty list
/// matches nothing. Forge lists apply only to CI jobs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolAccept {
    /// Recorded project names.
    pub projects: Option<Vec<String>>,
    /// Declared job names, not labels or generated fallback names.
    pub jobs: Option<Vec<String>>,
    /// Job kinds, in addition to the host's supported kinds.
    pub kinds: Option<Vec<Kind>>,
    /// Forge repository identities from polling or a successful API lookup.
    pub repositories: Option<Vec<String>>,
    /// Forge-authenticated run trigger logins.
    pub actors: Option<Vec<String>>,
    /// Verified forge branch names, without the `refs/heads/` prefix.
    pub branches: Option<Vec<String>>,
    /// Forge run events.
    pub events: Option<Vec<String>>,
}

impl PoolAccept {
    /// The first rule refusing the job, in configuration field order.
    #[must_use]
    pub fn exclusion(&self, job: &PoolJob) -> Option<&'static str> {
        let source = job.source.as_ref();
        let forge = source.and_then(|source| source.forge.as_ref());
        let name = (!job.ci || forge.is_some_and(|forge| forge.job_named))
            .then_some(job.name.as_deref())
            .flatten();
        self.source_exclusion(job.request.kind, job.ci, name, source)
    }

    /// Check intake metadata without constructing a placement or making a resource request.
    #[must_use]
    pub fn source_exclusion(
        &self,
        kind: JobKind,
        ci: bool,
        name: Option<&str>,
        source: Option<&crate::PoolJobSource>,
    ) -> Option<&'static str> {
        let forge = source.and_then(|source| source.forge.as_ref());
        let kind = match kind {
            JobKind::Container => Kind::Container,
            JobKind::Tla => Kind::Tla,
            JobKind::Quint => Kind::Quint,
        };
        [
            (
                rejects(
                    self.projects.as_deref(),
                    source.map(|source| source.project.as_str()),
                ),
                "accept.projects",
            ),
            (rejects(self.jobs.as_deref(), name), "accept.jobs"),
            (rejects(self.kinds.as_deref(), Some(&kind)), "accept.kinds"),
            (
                ci && rejects(
                    self.repositories.as_deref(),
                    forge.map(|forge| forge.repository.as_str()),
                ),
                "accept.repositories",
            ),
            (
                ci && rejects_glob_ignore_ascii_case(
                    self.actors.as_deref(),
                    forge.and_then(|forge| forge.actor.as_deref()),
                ),
                "accept.actors",
            ),
            (
                ci && rejects_glob(
                    self.branches.as_deref(),
                    forge
                        .and(source)
                        .and_then(|source| source.branch.as_deref()),
                ),
                "accept.branches",
            ),
            (
                ci && rejects(
                    self.events.as_deref(),
                    forge.and_then(|forge| forge.event.as_deref()),
                ),
                "accept.events",
            ),
        ]
        .into_iter()
        .find_map(|(refused, key)| refused.then_some(key))
    }
}

fn rejects<T: PartialEq<U>, U: ?Sized>(list: Option<&[T]>, actual: Option<&U>) -> bool {
    list.is_some_and(|list| {
        actual.is_none_or(|actual| !list.iter().any(|allowed| allowed == actual))
    })
}

/// Match `text` against a `*` wildcard pattern (exact match when `pattern` contains no `*`).
#[must_use]
pub fn matches_glob(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0, 0);
    let mut star = None;
    let mut match_ti = 0;
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            match_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            match_ti += 1;
            ti = match_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn rejects_glob(list: Option<&[String]>, actual: Option<&str>) -> bool {
    list.is_some_and(|list| {
        actual.is_none_or(|actual| !list.iter().any(|allowed| matches_glob(allowed, actual)))
    })
}

fn rejects_glob_ignore_ascii_case(list: Option<&[String]>, actual: Option<&str>) -> bool {
    list.is_some_and(|list| {
        actual.is_none_or(|actual| {
            let lower = actual.to_ascii_lowercase();
            !list
                .iter()
                .any(|allowed| matches_glob(&allowed.to_ascii_lowercase(), &lower))
        })
    })
}
