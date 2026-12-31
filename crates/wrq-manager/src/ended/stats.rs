//! The `/api/v1/stats` answer: what the jobs that finished declared against what they used, how long
//! they ran and how long they queued, per job name, group and size, computed on each read from the
//! ended-job projection and the published live job view.
//!
//! A finished job's row holds the fields this reads: kind, name, size, source project, outcome,
//! the declared CPUs and memory (as the job page shows them, capped included), the peak memory and
//! peak CPU use of its attempt (`usage`, with a TLA run's level series as a second witness for
//! memory), the attempt's start and end, and its submission time. They are enough for the
//! breakdowns, so nothing new is kept and history retention is unchanged.
//! Missing for the host totals, and kept since (`meter`): the CPU time and memory-time a job used
//! (only the last and the peak use were kept, not their integral) and when a waiting job waited
//! for memory or CPUs (only the current reason existed). A job that ran before they were kept is
//! left out of the totals. A job that never ran (no attempt) has no numbers and is left out.
use super::history::duration_millis;
use crate::forge_adapter::ForgeNames;
use crate::meter::Wait;
use crate::{http_views, Job, State};
use anyhow::Result;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;
use wrq_core::UnixMillis;
use wrq_runner::Phase;

#[path = "ended_stats.rs"]
mod ended_stats;
pub(crate) use ended_stats::read;

/// How far back the answer reaches, counted from the end of each job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Window {
    Hour,
    Day,
    Week,
    All,
}

impl Window {
    /// The `window` query value: `1h`, `24h`, `7d` or `all`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "1h" => Some(Self::Hour),
            "24h" => Some(Self::Day),
            "7d" => Some(Self::Week),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Hour => "1h",
            Self::Day => "24h",
            Self::Week => "7d",
            Self::All => "all",
        }
    }

    /// The earliest end time, in Unix milliseconds, a job in the window has at `now`.
    pub(crate) fn since(self, now: u64) -> u64 {
        let length = match self {
            Self::Hour => Duration::from_secs(3600),
            Self::Day => Duration::from_secs(24 * 3600),
            Self::Week => Duration::from_secs(7 * 24 * 3600),
            Self::All => return 0,
        };
        UnixMillis::from_millis(now)
            .saturating_sub(length)
            .as_millis()
    }
}

/// What one ended job contributes. Memory is in GiB and times in seconds.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Finished {
    pub id: String,
    pub kind: String,
    pub name: String,
    /// `small`, `medium` or `big` for a model check, `container` for the base kind.
    pub size: String,
    pub project: String,
    pub forge_name: Option<String>,
    pub outcome: String,
    pub ended_ms: u64,
    pub declared_gib: f64,
    pub cpus: u32,
    pub peak_gib: f64,
    pub peak_cpus: f64,
    /// Running time across resumes, the figure a size's time cap applies to.
    pub running_s: f64,
    /// The size's time cap; none for a container job.
    pub cap_s: Option<u64>,
    /// Submitted to started. None for a resumed or resubmitted run: its submission time is not
    /// the start of this wait.
    pub wait_s: Option<f64>,
    /// Whether the job's use was metered (it ran after `meter` was kept).
    pub metered: bool,
    /// CPU-seconds and GiB-seconds of memory the job used.
    pub used_cpu_s: f64,
    pub used_gib_s: f64,
}

impl Finished {
    /// The numbers of `job`, or none when it has not stopped or never ran.
    pub(crate) fn of(state: &State, job: &Job, _host: &str) -> Result<Option<Self>> {
        let (Some(attempt), Some(outcome)) = (&job.attempt, &job.outcome) else {
            return Ok(None);
        };
        if !matches!(job.phase, Phase::Ended | Phase::Paused) {
            return Ok(None);
        }
        let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
        let kind = file.kind(&job.name)?.as_str().to_owned();
        let tla = file.tla(&job.name)?;
        let quint = file.quint(&job.name)?;
        let selected = tla
            .map(|declaration| http_views::tla_size(job, declaration))
            .or_else(|| quint.map(|declaration| http_views::quint_size(job, declaration)));
        let (size, cpus, declared_gib, cap_s) = if let Some(selected) = selected {
            let (cpus, memory_mib, cap_s, _) = http_views::model_figures(state, job, selected);
            (
                selected.name().to_owned(),
                cpus,
                http_views::gib(memory_mib.saturating_mul(1 << 20)),
                cap_s,
            )
        } else {
            let resources = file.job(&job.name)?.resources;
            let memory = state
                .memory_cap(job)
                .map_or(resources.memory.bytes(), |cap| cap.cap_mib << 20);
            (
                "container".to_owned(),
                resources.cpus,
                http_views::gib(memory),
                None,
            )
        };
        let seconds = |ms: u64| Duration::from_millis(ms).as_secs_f64();
        let ended = job.ended_ms.or(attempt.ended_ms);
        let peak = attempt.usage.peak_memory.max(
            attempt
                .level_series
                .iter()
                .filter_map(|record| record.resources.memory_peak)
                .max()
                .unwrap_or(0),
        );
        let first_attempt = job.attempt_number == 0 && job.run.started_ms.is_none();
        Ok(Some(Self {
            id: job.id.clone(),
            kind,
            name: job.name.clone(),
            size,
            project: job.source.project.clone(),
            forge_name: None,
            outcome: http_views::outcome_counted(outcome).into(),
            ended_ms: ended.unwrap_or(job.submitted_ms),
            declared_gib,
            cpus,
            peak_gib: http_views::gib(peak),
            // Thousandths of a CPU, which `seconds` turns into CPUs.
            peak_cpus: seconds(attempt.usage.peak_cpu_millis),
            running_s: seconds(
                job.prior_running_ms.saturating_add(duration_millis(
                    attempt
                        .ended_at()
                        .unwrap_or_else(|| attempt.started_at())
                        .saturating_duration_since(attempt.started_at()),
                )),
            ),
            cap_s,
            wait_s: first_attempt.then(|| {
                seconds(duration_millis(
                    attempt
                        .started_at()
                        .saturating_duration_since(UnixMillis::from_millis(job.submitted_ms)),
                ))
            }),
            metered: job.meter.used_at_ms != 0,
            used_cpu_s: seconds(job.meter.cpu_ms),
            // MiB-milliseconds to GiB-seconds.
            used_gib_s: seconds(job.meter.mem_mib_ms) / 1024.0,
        }))
    }

    /// Whether the `project`, `kind` and `outcome` of `query` that are set all name this job.
    fn matches(&self, query: &BTreeMap<String, String>) -> bool {
        [
            ("project", self.project.as_str()),
            ("kind", self.kind.as_str()),
            ("outcome", self.outcome.as_str()),
        ]
        .into_iter()
        .all(|(key, value)| query.get(key).is_none_or(|wanted| wanted == value))
    }
}

/// The value at `pct` percent of the ascending `sorted` values, interpolated between the two
/// nearest ranks, so the median of an even count is the mean of the middle pair. Empty gives 0.
pub(crate) fn percentile(sorted: &[f64], pct: usize) -> f64 {
    let scaled = pct.min(100) * sorted.len().saturating_sub(1);
    let (low, rest) = (scaled / 100, scaled % 100);
    let at = |index: usize| sorted.get(index).copied().unwrap_or(0.0);
    let below = at(low);
    match u8::try_from(rest) {
        Ok(rest) if rest > 0 => below + (at(low + 1) - below) * f64::from(rest) / 100.0,
        _ => below,
    }
}

/// A distribution's median, 95th percentile and largest value.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct Spread {
    pub median: f64,
    pub p95: f64,
    pub max: f64,
}

impl Spread {
    fn of(mut values: Vec<f64>) -> Self {
        values.sort_by(f64::total_cmp);
        Self {
            median: percentile(&values, 50),
            p95: percentile(&values, 95),
            max: percentile(&values, 100),
        }
    }
}

/// The columns shared by name, size and job group rows.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Numbers {
    pub runs: usize,
    /// How many runs ended with each outcome (`passed`, `failed`, `paused`, `at_cap`, `oom`, ...).
    pub outcomes: BTreeMap<String, usize>,
    /// Median declared memory; omitted from model-check groups, as are the peaks and ratio.
    pub declared_gib: Option<f64>,
    pub peak_max_gib: Option<f64>,
    pub peak_median_gib: Option<f64>,
    pub peak_p95_gib: Option<f64>,
    /// Declared over the largest peak; none when the peak is zero or not shown.
    pub ratio: Option<f64>,
    pub cpus: f64,
    pub peak_cpus_max: f64,
    pub running_s: Spread,
    pub cap_s: Option<u64>,
    /// None when no run has a wait of its own.
    pub wait_s: Option<Spread>,
    /// The memory held and never used: (declared - largest peak) GiB for the median running
    /// hour. The default order of the per-name table.
    pub waste_gib_h: f64,
}

/// The numbers of one group of `runs`, which must not be empty.
pub(crate) fn numbers(runs: &[&Finished]) -> Numbers {
    let column = |value: fn(&Finished) -> f64| runs.iter().map(|run| value(run)).collect();
    let mut outcomes = BTreeMap::new();
    for run in runs {
        *outcomes.entry(run.outcome.as_str()).or_insert(0) += 1;
    }
    let peaks = Spread::of(column(|run| run.peak_gib));
    let declared = Spread::of(column(|run| run.declared_gib)).median;
    let running = Spread::of(column(|run| run.running_s));
    let waits: Vec<f64> = runs.iter().filter_map(|run| run.wait_s).collect();
    Numbers {
        runs: runs.len(),
        outcomes: outcomes
            .into_iter()
            .map(|(name, count)| (name.into(), count))
            .collect(),
        declared_gib: Some(declared),
        peak_max_gib: Some(peaks.max),
        peak_median_gib: Some(peaks.median),
        peak_p95_gib: Some(peaks.p95),
        ratio: (peaks.max > 0.0).then(|| declared / peaks.max),
        cpus: Spread::of(column(|run| f64::from(run.cpus))).median,
        peak_cpus_max: Spread::of(column(|run| run.peak_cpus)).max,
        running_s: running,
        cap_s: runs.iter().find_map(|run| run.cap_s),
        wait_s: (!waits.is_empty()).then(|| Spread::of(waits)),
        waste_gib_h: (declared - peaks.max).max(0.0) * running.median / 3600.0,
    }
}

/// What the host held against what its jobs used, and how often a job waited for memory or CPUs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct Totals {
    /// Runs counted: those whose use was metered.
    pub runs: usize,
    pub reserved_gib_h: f64,
    pub used_gib_h: f64,
    /// The share of the reserved memory never used; none when nothing was reserved.
    pub unused_share: Option<f64>,
    pub reserved_cpu_h: f64,
    pub used_cpu_h: f64,
    /// CPU-hours of the host's CPUs over the window that no job reserved.
    pub idle_cpu_h: f64,
    pub cpus: usize,
    /// The hours the window covers: from its start, or the first job, to now.
    pub hours: f64,
    /// The shares of those hours in which a job waited for memory, and for CPUs.
    pub memory_bound: f64,
    pub cpu_bound: f64,
}

/// The total length of the union of the `spans` that lie within `from` and `now`.
fn covered(
    mut spans: Vec<(UnixMillis, UnixMillis)>,
    from: UnixMillis,
    now: UnixMillis,
) -> Duration {
    spans.sort_unstable();
    let (mut total, mut reached) = (Duration::ZERO, from);
    for (start, end) in spans {
        let (start, end) = (start.max(reached), end.min(now));
        if end > start {
            total += end.saturating_duration_since(start);
            reached = end;
        }
    }
    total
}

/// The totals of the `runs` that ended in the window, which began at `from`, and the `waits` of
/// every job, for a host of `cpus`. A run counts whole, by its end, not clipped to the window.
pub(crate) fn totals(
    runs: &[&Finished],
    waits: &[Wait],
    cpus: usize,
    from: u64,
    now: u64,
) -> Totals {
    let metered: Vec<_> = runs.iter().filter(|run| run.metered).collect();
    let hours_of =
        |value: fn(&Finished) -> f64| metered.iter().map(|run| value(run) / 3600.0).sum::<f64>();
    let reserved_gib_h = hours_of(|run| run.declared_gib * run.running_s);
    let used_gib_h = hours_of(|run| run.used_gib_s);
    let reserved_cpu_h = hours_of(|run| f64::from(run.cpus) * run.running_s);
    let (from, now) = (UnixMillis::from_millis(from), UnixMillis::from_millis(now));
    let observed = now.saturating_duration_since(from);
    let hours = observed.as_secs_f64() / 3600.0;
    let share = |memory: bool| {
        if observed.is_zero() {
            return 0.0;
        }
        let spans = waits
            .iter()
            .filter(|wait| wait.memory == memory)
            .map(|wait| {
                (
                    UnixMillis::from_millis(wait.from_ms),
                    UnixMillis::from_millis(wait.to_ms),
                )
            })
            .collect();
        covered(spans, from, now).as_secs_f64() / observed.as_secs_f64()
    };
    #[expect(clippy::cast_precision_loss, reason = "a CPU count is small")]
    let capacity = cpus as f64 * hours;
    Totals {
        runs: metered.len(),
        reserved_gib_h,
        used_gib_h,
        unused_share: (reserved_gib_h > 0.0).then(|| (1.0 - used_gib_h / reserved_gib_h).max(0.0)),
        reserved_cpu_h,
        used_cpu_h: hours_of(|run| run.used_cpu_s),
        idle_cpu_h: (capacity - reserved_cpu_h).max(0.0),
        cpus,
        hours,
        memory_bound: share(true),
        cpu_bound: share(false),
    }
}

/// The CPUs of the host, or of every host of the pool.
pub(crate) fn cpu_count(state: &State) -> usize {
    let count = |config: &wrq_core::HostConfig| {
        [wrq_core::Side::Tla, wrq_core::Side::General]
            .iter()
            .map(|side| config.home(*side).len())
            .sum::<usize>()
    };
    state.pool.as_ref().map_or_else(
        || count(state.ledger.config()),
        |pool| {
            pool.hosts
                .values()
                .map(|host| count(host.ledger.config()))
                .sum()
        },
    )
}

#[derive(Serialize)]
struct NameRow {
    kind: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    forge_name: Option<String>,
    /// The job of this name that ended last: the page opens it from the name.
    latest_job: String,
    #[serde(flatten)]
    numbers: Numbers,
}

/// Within one project, a model-check kind or a container job name.
#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct JobGroup<'a> {
    kind: &'a str,
    project: &'a str,
    name: Option<&'a str>,
}

#[derive(Serialize)]
struct OverviewRow<'a> {
    #[serde(flatten)]
    group: JobGroup<'a>,
    latest_job: &'a str,
    #[serde(flatten)]
    numbers: Numbers,
}

fn latest_job<'a>(runs: &[&'a Finished]) -> &'a str {
    runs.iter()
        .max_by_key(|run| run.ended_ms)
        .map_or("", |run| run.id.as_str())
}

fn overview<'a>(finished: &[&'a Finished]) -> Vec<OverviewRow<'a>> {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for run in finished {
        let container = run.kind == "container";
        let group = JobGroup {
            kind: &run.kind,
            project: &run.project,
            name: container.then_some(run.name.as_str()),
        };
        groups.entry(group).or_default().push(*run);
    }
    let mut rows: Vec<_> = groups
        .into_iter()
        .map(|(group, runs)| {
            let mut numbers = numbers(&runs);
            if group.name.is_none() {
                // Keep waste but don't display a single memory declaration or peak for mixed models.
                numbers.declared_gib = None;
                numbers.peak_max_gib = None;
                numbers.peak_median_gib = None;
                numbers.peak_p95_gib = None;
                numbers.ratio = None;
            }
            OverviewRow {
                group,
                latest_job: latest_job(&runs),
                numbers,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        a.group
            .project
            .cmp(b.group.project)
            .then_with(|| b.numbers.waste_gib_h.total_cmp(&a.numbers.waste_gib_h))
    });
    rows
}

#[derive(Serialize)]
struct SizeRow {
    size: String,
    #[serde(flatten)]
    numbers: Numbers,
}

/// The order sizes are shown in; anything else (container) comes last.
pub(crate) fn size_rank(size: &str) -> usize {
    ["small", "medium", "big"]
        .iter()
        .position(|name| *name == size)
        .unwrap_or(3)
}

/// Prefer a repository lookup to a log-derived name, then the most recent submission.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
struct RepoName<'a> {
    resolved: bool,
    submitted_ms: u64,
    name: &'a str,
}

struct CiSource {
    forge: String,
    forge_name: Option<String>,
    repo_id: u64,
    project: String,
    resolved: bool,
}

impl From<&crate::ForgeSource> for CiSource {
    fn from(ci: &crate::ForgeSource) -> Self {
        Self {
            forge: ci.forge.clone(),
            forge_name: ci.forge_name.clone(),
            repo_id: ci.repo_id,
            project: ci.project.clone(),
            resolved: ci.resolved_repository,
        }
    }
}

/// Known names across all retained jobs, including those outside the selected window.
struct CiProjects<'a> {
    names: BTreeMap<(&'a str, Option<&'a str>, u64), RepoName<'a>>,
    forges: &'a ForgeNames,
}

impl<'a> CiProjects<'a> {
    fn key(forges: &'a ForgeNames, ci: &'a CiSource) -> (&'a str, Option<&'a str>, u64) {
        (
            &ci.forge,
            forges.visible(ci.forge_name.as_deref(), true),
            ci.repo_id,
        )
    }

    fn collect(forges: &'a ForgeNames, sources: impl Iterator<Item = (u64, &'a CiSource)>) -> Self {
        let mut names = BTreeMap::new();
        for (submitted_ms, ci) in sources {
            // A resolved project (from the API or the log) has the form owner/repository.
            if let Some((_, name)) = ci.project.rsplit_once('/') {
                let candidate = RepoName {
                    resolved: ci.resolved,
                    submitted_ms,
                    name,
                };
                let known = names.entry(Self::key(forges, ci)).or_insert(candidate);
                *known = (*known).max(candidate);
            }
        }
        Self { names, forges }
    }

    fn project(&self, ci: &'a CiSource) -> String {
        let project = self.names.get(&Self::key(self.forges, ci)).map_or_else(
            || format!("repo-{} ci", ci.repo_id),
            |known| format!("{} ci", known.name),
        );
        if let Some(name) = self.forges.visible(ci.forge_name.as_deref(), false) {
            format!("{name}: {project}")
        } else {
            project
        }
    }
}

/// Maximum distinct filter choices, and maximum UTF-8 bytes per choice.
const CHOICES_MAX: usize = 500;
const CHOICE_BYTES_MAX: usize = 128;

/// Bounded, sorted filter choices across the retained ledger, not just the selected window.
#[derive(Default, Serialize)]
pub(crate) struct StatsChoices {
    projects: std::collections::BTreeSet<String>,
    kinds: std::collections::BTreeSet<String>,
    truncated: bool,
}

impl StatsChoices {
    fn insert(&mut self, project: String, kind: String) {
        for (set, text) in [(&mut self.projects, project), (&mut self.kinds, kind)] {
            if text.len() > CHOICE_BYTES_MAX {
                self.truncated = true;
            } else {
                set.insert(text);
                if set.len() > CHOICES_MAX {
                    set.pop_last();
                    self.truncated = true;
                }
            }
        }
    }
}

/// The compact fields needed to answer Stats.
pub(crate) struct StatsInput {
    in_window: Vec<Finished>,
    waits: Vec<Wait>,
    first: u64,
    cpus: usize,
    now: u64,
}

#[cfg(test)]
impl StatsInput {
    pub(crate) fn run_count(&self) -> usize {
        self.in_window.len()
    }
}

#[cfg(test)]
pub(crate) fn input(state: &State, host: &str, window: Window, now: u64) -> Result<StatsInput> {
    let since = window.since(now);
    let mut in_window = Vec::new();
    let forge_names = ForgeNames::capture(state);
    let sources: BTreeMap<_, _> = state
        .jobs
        .values()
        .filter_map(|job| {
            Some((
                job.id.as_str(),
                (job.submitted_ms, CiSource::from(job.forgejo.as_ref()?)),
            ))
        })
        .collect();
    let ci_projects = CiProjects::collect(&forge_names, sources.values().map(|(ms, ci)| (*ms, ci)));
    for job in state.jobs.values() {
        if let Some(mut run) = Finished::of(state, job, host)? {
            if run.ended_ms >= since {
                if let Some((_, source)) = sources.get(job.id.as_str()) {
                    run.project = ci_projects.project(source);
                    run.forge_name = forge_names
                        .visible(source.forge_name.as_deref(), false)
                        .map(str::to_owned);
                }
                in_window.push(run);
            }
        }
    }
    let first = state
        .jobs
        .values()
        .map(|job| job.submitted_ms)
        .min()
        .unwrap_or(now);
    let waits = state
        .jobs
        .values()
        .flat_map(|job| job.meter.waits.iter().cloned())
        .collect();
    Ok(StatsInput {
        in_window,
        waits,
        first,
        cpus: cpu_count(state),
        now,
    })
}

/// Aggregate the coordinator's compact input outside the coordinator loop.
pub(crate) fn stats(input: &StatsInput, query: &BTreeMap<String, String>, window: Window) -> Value {
    let in_window = &input.in_window;
    let finished: Vec<_> = in_window.iter().filter(|run| run.matches(query)).collect();
    let mut names: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut forges: BTreeMap<_, (usize, BTreeMap<_, usize>)> = BTreeMap::new();
    let mut sizes: BTreeMap<&str, Vec<&Finished>> = BTreeMap::new();
    for run in finished.iter().copied() {
        names
            .entry((
                run.kind.as_str(),
                run.name.as_str(),
                run.forge_name.as_deref(),
            ))
            .or_default()
            .push(run);
        if let Some(forge) = &run.forge_name {
            let (runs, outcomes) = forges.entry(forge).or_default();
            *runs += 1;
            *outcomes.entry(run.outcome.as_str()).or_default() += 1;
        }
        sizes.entry(run.size.as_str()).or_default().push(run);
    }
    let mut names: Vec<_> = names
        .into_iter()
        .map(|((kind, name, forge_name), runs)| NameRow {
            kind: kind.into(),
            name: name.into(),
            forge_name: forge_name.map(str::to_owned),
            latest_job: latest_job(&runs).into(),
            numbers: numbers(&runs),
        })
        .collect();
    names.sort_by(|a, b| b.numbers.waste_gib_h.total_cmp(&a.numbers.waste_gib_h));
    let mut sizes: Vec<_> = sizes
        .into_iter()
        .map(|(size, runs)| SizeRow {
            size: size.into(),
            numbers: numbers(&runs),
        })
        .collect();
    sizes.sort_by_key(|row| size_rank(&row.size));
    // The host's totals ignore the filters: the filters choose jobs, the host is the host.
    let all: Vec<_> = in_window.iter().collect();
    let host_totals = totals(
        &all,
        &input.waits,
        input.cpus,
        window.since(input.now).max(input.first),
        input.now,
    );
    let mut value = serde_json::json!({
        "window": window.name(), "runs": finished.len(), "names": names,
        "overview": overview(&finished), "sizes": sizes, "totals": host_totals,
    });
    if !forges.is_empty() {
        let rows: Vec<_> = forges
            .into_iter()
            .map(|(forge_name, (runs, outcomes))| {
                serde_json::json!({
                    "forge_name": forge_name, "runs": runs, "outcomes": outcomes,
                })
            })
            .collect();
        value
            .as_object_mut()
            .expect("stats is a JSON object")
            .insert("ci_by_forge".into(), serde_json::json!(rows));
    }
    value
}
