//! Job storage with dirty tracking for incrementally published read views. The mutable map
//! accessors deliberately mirror the map API so every such access preserves dirty tracking.
use crate::Job;
use std::{
    borrow::Borrow,
    collections::{BTreeMap, BTreeSet},
    ops::{Deref, Index},
    sync::Arc,
};

/// The coordinator's jobs. Mutable access records which views must be rebuilt.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Jobs {
    jobs: BTreeMap<String, Arc<Job>>,
    #[serde(skip)]
    dirty: BTreeSet<String>,
    #[serde(skip)]
    version: Option<u64>,
}

impl Clone for Jobs {
    fn clone(&self) -> Self {
        Self {
            jobs: self.jobs.clone(),
            dirty: self.dirty.clone(),
            version: None,
        }
    }
}

impl Deref for Jobs {
    type Target = BTreeMap<String, Arc<Job>>;
    fn deref(&self) -> &Self::Target {
        &self.jobs
    }
}

impl<Q: ?Sized> Index<&Q> for Jobs
where
    String: Borrow<Q>,
    Q: Ord,
{
    type Output = Job;
    fn index(&self, id: &Q) -> &Job {
        self.jobs.index(id).as_ref()
    }
}

impl<'a> IntoIterator for &'a mut Jobs {
    type Item = (&'a String, &'a mut Job);
    type IntoIter = std::iter::Map<
        std::collections::btree_map::IterMut<'a, String, Arc<Job>>,
        fn((&'a String, &'a mut Arc<Job>)) -> (&'a String, &'a mut Job),
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.mark_all_dirty();
        self.jobs
            .iter_mut()
            .map(|(id, job)| (id, Arc::make_mut(job)))
    }
}

impl Jobs {
    /// Identifies this working set until the next mutable access, independently of
    /// list publication consuming `dirty`. Clones and reloads get fresh versions.
    pub(crate) fn version(&mut self) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        *self
            .version
            .get_or_insert_with(|| NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }

    fn mark_all_dirty(&mut self) {
        self.version = None;
        self.dirty.extend(self.jobs.keys().cloned());
    }

    /// Insert or replace a job.
    pub fn insert(&mut self, id: String, job: Job) -> Option<Job> {
        self.version = None;
        self.dirty.insert(id.clone());
        self.jobs
            .insert(id, Arc::new(job))
            .map(Arc::unwrap_or_clone)
    }
    /// Access an entry for mutation or insertion.
    pub fn entry(
        &mut self,
        id: String,
    ) -> std::collections::btree_map::Entry<'_, String, Arc<Job>> {
        self.version = None;
        self.dirty.insert(id.clone());
        self.jobs.entry(id)
    }
    /// Access a job for mutation.
    pub fn get_mut<Q>(&mut self, id: &Q) -> Option<&mut Job>
    where
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let (key, _) = self.jobs.get_key_value(id)?;
        self.version = None;
        self.dirty.insert(key.clone());
        self.jobs.get_mut(id).map(Arc::make_mut)
    }
    /// Remove a job.
    pub fn remove<Q>(&mut self, id: &Q) -> Option<Job>
    where
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        let (key, _) = self.jobs.get_key_value(id)?;
        self.version = None;
        self.dirty.insert(key.clone());
        self.jobs.remove(id).map(Arc::unwrap_or_clone)
    }
    /// Access all jobs for mutation.
    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Job> {
        self.mark_all_dirty();
        self.jobs.values_mut().map(Arc::make_mut)
    }
    /// Iterate through all jobs for mutation.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut Job)> {
        self.mark_all_dirty();
        self.jobs
            .iter_mut()
            .map(|(id, job)| (id, Arc::make_mut(job)))
    }
    /// Retain selected jobs; the predicate can mutate them.
    pub fn retain(&mut self, f: impl FnMut(&String, &mut Job) -> bool) {
        self.mark_all_dirty();
        let mut f = f;
        self.jobs.retain(|id, job| f(id, Arc::make_mut(job)));
    }
    /// Remove every job.
    pub fn clear(&mut self) {
        self.mark_all_dirty();
        self.jobs.clear();
    }
    /// The jobs as a shared immutable snapshot.
    pub fn snapshot(&self) -> BTreeMap<String, Arc<Job>> {
        self.jobs.clone()
    }
    /// Access one job.
    pub fn get<Q>(&self, id: &Q) -> Option<&Job>
    where
        String: Borrow<Q>,
        Q: Ord + ?Sized,
    {
        self.jobs.get(id).map(AsRef::as_ref)
    }
    pub(crate) fn shared(&self, id: &str) -> Option<&Arc<Job>> {
        self.jobs.get(id)
    }

    /// Iterate over jobs.
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Job> {
        self.jobs.values().map(AsRef::as_ref)
    }
    /// Iterate over ids and jobs.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&String, &Job)> {
        self.jobs.iter().map(|(id, job)| (id, job.as_ref()))
    }
    pub(crate) fn checkpoint(&self, id: &str) -> (Option<Arc<Job>>, bool) {
        (self.jobs.get(id).cloned(), self.dirty.contains(id))
    }

    pub(crate) fn restore(&mut self, id: String, before: (Option<Arc<Job>>, bool)) {
        self.version = None;
        match before.0 {
            Some(job) => {
                self.jobs.insert(id.clone(), job);
            }
            None => {
                self.jobs.remove(&id);
            }
        }
        if before.1 {
            self.dirty.insert(id);
        } else {
            self.dirty.remove(&id);
        }
    }

    pub(crate) fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    pub(crate) fn take_dirty(&mut self) -> BTreeSet<String> {
        std::mem::take(&mut self.dirty)
    }
}

/// Compact list fields, or the view error a reader must report.
pub(crate) type ListView = Result<crate::http_views::CommonListRecord, String>;

/// List data and the ledger and pool used to compose host and queue views.
pub(crate) struct ListSnapshot {
    captured_at: std::time::Instant,
    publication: u64,
    pub(crate) jobs: Arc<BTreeMap<String, Arc<ListView>>>,
    pub(crate) client_jobs: Arc<Vec<Arc<Job>>>,
    pub(crate) replay_jobs: BTreeMap<String, Arc<Job>>,
    /// The jobs not supplied by SQLite. None means the whole client snapshot.
    pub(crate) http_indices: Option<Arc<[usize]>>,
    pub(crate) recovering: Option<usize>,
    pub(crate) recovery_checked: Option<usize>,
    pub(crate) ledger: wrq_core::Ledger,
    pub(crate) pool: Option<wrq_core::Pool>,
    pub(crate) forge_names: crate::forge_adapter::ForgeNames,
    pub(crate) drain: Result<crate::drain_view::DrainSnapshot, String>,
    pub(crate) duration_history: crate::duration_history::DurationHistory,
    pub(crate) waiting: BTreeMap<String, Vec<crate::ClientWaiting>>,
    pub(crate) head_waiting: Option<String>,
    pub(crate) head_memory_split: Option<wrq_core::MemorySplit>,
    pub(crate) elastic_targets: Vec<wrq_api::types::ElasticGroupTarget>,
    pub(crate) peer_queues: Vec<wrq_api::types::PeerQueueView>,
    pub(crate) steal_placeholders: Vec<wrq_api::types::StealPlaceholderView>,
    pub(crate) service_waits: BTreeMap<wrq_core::JobId, String>,
    pub(crate) legacy_ci: crate::forge_adapter::LegacyCi,
    positions: BTreeMap<String, usize>,
    pub(crate) host: String,
}

impl ListSnapshot {
    pub(crate) fn publication_stamp(&self) -> String {
        static EPOCH: std::sync::LazyLock<uuid::Uuid> =
            std::sync::LazyLock::new(uuid::Uuid::new_v4);
        format!("{}:{}", EPOCH.simple(), self.publication)
    }

    pub(crate) fn waiting_count(&self) -> usize {
        self.positions.len()
    }

    pub(crate) fn running_count(&self) -> usize {
        self.pool.as_ref().map_or_else(
            || self.ledger.running().len(),
            |pool| {
                pool.hosts
                    .values()
                    .map(|host| host.ledger.running().len())
                    .sum()
            },
        )
    }

    pub(crate) fn has_work(&self) -> bool {
        let busy = |ledger: &wrq_core::Ledger| {
            !ledger.running().is_empty() || ledger.frozen().next().is_some()
        };
        self.waiting_count() != 0
            || self.pool.as_ref().map_or_else(
                || busy(&self.ledger),
                |pool| pool.hosts.values().any(|host| busy(&host.ledger)),
            )
    }

    pub(crate) fn selected_pool_ledger(&self, host: Option<&str>) -> Option<&wrq_core::Ledger> {
        self.pool
            .as_ref()?
            .hosts
            .get(host?)
            .map(|host| &host.ledger)
    }

    pub(crate) fn page_state(&self) -> crate::State {
        crate::State {
            ledger: self.ledger.clone(),
            pool: self.pool.clone(),
            legacy_ci: self.legacy_ci.clone(),
            jobs: Jobs::default(),
            ci_handles: BTreeMap::new(),
            enrolled_hosts: Default::default(),
            elastic_targets: Vec::new(),
            peer_queues: Vec::new(),
            peer_executor: Default::default(),
            peer_owner: Default::default(),
            service_waits: BTreeMap::new(),
            history: None,
            duration_history: crate::duration_history::DurationHistory::default(),
        }
    }

    pub(crate) fn age_ms(&self) -> u64 {
        u64::try_from(self.captured_at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    pub(crate) fn http_jobs(&self) -> impl Iterator<Item = &Arc<Job>> {
        let all = if self.http_indices.is_none() {
            self.client_jobs.as_slice()
        } else {
            &[]
        };
        all.iter().chain(
            self.http_indices
                .as_deref()
                .unwrap_or_default()
                .iter()
                .filter_map(|&index| self.client_jobs.get(index)),
        )
    }

    pub(crate) fn queued_progress(&self, job: &Job) -> crate::Progress {
        let reason =
            crate::model::queued_reason(&self.ledger, self.pool.as_ref(), &self.service_waits, job);
        let waiting_for = reason.map(bound_waiting_reason);
        crate::Progress {
            position: self
                .positions
                .get(&job.id)
                .and_then(|position| u64::try_from(*position).ok()),
            waiting_for,
            ..crate::Progress::default()
        }
    }
}

pub(crate) fn bound_waiting_reason(text: String) -> String {
    if text.len() <= 4096 {
        return text;
    }
    let end = text.floor_char_boundary(4093);
    format!("{}...", &text[..end])
}

pub(crate) fn list_dynamic<'a>(
    snapshot: &'a ListSnapshot,
    compact: &'a crate::http_views::CommonListRecord,
    now: wrq_core::UnixMillis,
) -> (u64, Option<usize>, Option<&'a str>) {
    let elapsed = compact.attempt_times.map_or(0, |(start, end)| {
        end.unwrap_or(now)
            .saturating_duration_since(start)
            .as_secs()
    });
    let host = (snapshot.pool.is_none() || compact.selected_host.is_some())
        .then(|| compact.display_host.as_deref().unwrap_or(&snapshot.host));
    (elapsed, snapshot.positions.get(&compact.id).copied(), host)
}

/// Capture declared memory only when a reload can change the job's memory preview.
fn unstarted_container_memory(
    state: &crate::State,
    job: &crate::Job,
) -> anyhow::Result<Option<u64>> {
    if job.attempt.is_some()
        || job.admitted.is_some()
        || job.tla.is_some()
        || state.queued_tmpfs_memory_mib(job).is_some()
    {
        return Ok(None);
    }
    let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
    if file.kind(&job.name)? != wrq_core::Kind::Container {
        return Ok(None);
    }
    Ok(Some(file.job(&job.name)?.resources.memory.bytes()))
}

pub(crate) struct ModelConfig {
    pub(crate) size: wrq_core::Size,
    pub(crate) memory_mib: Option<u64>,
    pub(crate) timeout_secs: Option<u64>,
    pub(crate) checkpoint_cpus: Option<u32>,
}

pub(crate) fn list_config_figures(
    snapshot: &ListSnapshot,
    compact: &crate::http_views::CommonListRecord,
) -> (
    f64,
    u32,
    Option<u32>,
    Option<u64>,
    serde_json::Value,
    Option<String>,
) {
    let pool_ledger = snapshot.selected_pool_ledger(compact.selected_host.as_deref());
    let container_ledger = if snapshot.pool.is_none() {
        Some(&snapshot.ledger)
    } else {
        pool_ledger
    };
    let model_ledger = pool_ledger.unwrap_or(&snapshot.ledger);
    let preview_cap = compact.unstarted_container_memory.and_then(|declared| {
        container_ledger?.preview_container_cap(
            &wrq_core::JobId::new(&compact.id),
            declared.div_ceil(1 << 20),
        )
    });
    let mut memory = compact
        .unstarted_container_memory
        .map_or(compact.mem_gib, |declared| {
            crate::http_views::gib(preview_cap.map_or(declared, |cap| cap.cap_mib << 20))
        });
    let (cpus, workers) = compact.model_config.as_ref().map_or_else(
        || {
            (
                compact.cpus,
                compact.model.as_ref().map(|model| model.workers),
            )
        },
        |model| {
            let cpus = model
                .checkpoint_cpus
                .unwrap_or(model_ledger.config().size(model.size).cpus);
            (cpus, Some(cpus))
        },
    );
    let mut cap = compact.cap_s;
    let mut pause = compact.pause.clone();
    if let Some(model) = &compact.model_config {
        let size = model_ledger.config().size(model.size);
        memory = crate::http_views::gib(
            model
                .memory_mib
                .unwrap_or(size.memory_mib)
                .saturating_mul(1 << 20),
        );
        cap = Some(size.time_cap_secs);
        if let Some(tla) = pause.get_mut("tla") {
            tla["cap_s"] = serde_json::json!(compact
                .observed_cap_s
                .or(model.timeout_secs)
                .unwrap_or(size.time_cap_secs));
        }
    }
    let note = compact.unstarted_container_memory.map_or_else(
        || compact.memory_note.clone(),
        |_| preview_cap.map(|cap| cap.to_string()),
    );
    (memory, cpus, workers, cap, pause, note)
}

fn model_config(job: &crate::Job) -> anyhow::Result<Option<ModelConfig>> {
    if job.admitted.is_some() {
        return Ok(None);
    }
    let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
    let tla = file.tla(&job.name)?;
    let quint = file.quint(&job.name)?;
    let size = tla
        .map(|item| crate::http_views::tla_size(job, item))
        .or_else(|| quint.map(|item| crate::http_views::quint_size(job, item)));
    size.map(|size| {
        Ok(ModelConfig {
            size,
            memory_mib: job.resume.as_ref().and_then(|resume| resume.memory_mib),
            timeout_secs: job.resume.as_ref().and_then(|resume| resume.timeout_secs),
            checkpoint_cpus: job.tlc_checkpoint_cpus()?,
        })
    })
    .transpose()
}

/// Build the common list fields for both the live snapshot and a pending ended record.
pub(crate) fn compact_list(
    state: &crate::State,
    job: &Job,
    host: &str,
) -> anyhow::Result<crate::http_views::CommonListRecord> {
    let value =
        crate::http_views::job_fields_at(state, job, host, false, crate::service::now_unix())?;
    let mut compact: crate::http_views::CommonListRecord = serde_json::from_value(value)?;
    compact.recorded_forge_name = job
        .forgejo
        .as_ref()
        .and_then(|source| source.forge_name.clone());
    compact.observed_cap_s = job
        .attempt
        .as_ref()
        .and_then(|attempt| attempt.timeout_ms)
        .map(|ms| ms / 1000);
    compact.attempt_times = job.active_timestamps();
    compact.unstarted_container_memory = unstarted_container_memory(state, job)?;
    compact.selected_host.clone_from(&job.host);
    compact.display_host = job
        .attempt
        .as_ref()
        .map_or_else(|| job.host.clone(), |attempt| Some(attempt.host.clone()));
    compact.model_config = model_config(job)?;
    compact.stopping_at = job
        .stopping_ms
        .filter(|_| job.phase == wrq_runner::Phase::Stopping)
        .map(wrq_core::UnixMillis::from_millis);
    if job.pause_kind() == Some(wrq_runner::PauseKind::Cap)
        || (compact.model.is_some()
            && matches!(
                job.phase,
                wrq_runner::Phase::Queued | wrq_runner::Phase::Running
            ))
    {
        let last = job
            .attempt
            .as_ref()
            .into_iter()
            .flat_map(|attempt| &attempt.level_series)
            .rfind(|record| record.kind == "level" && record.counts_known)
            .map_or(0, |record| record.running_ms);
        compact.cap_running = Some((
            std::time::Duration::from_millis(job.prior_running_ms),
            std::time::Duration::from_millis(last),
        ));
    }
    let counted = job
        .attempt
        .as_ref()
        .and_then(|attempt| attempt.log_lines)
        .filter(|_| job.phase == wrq_runner::Phase::Ended);
    if let Some(lines) = counted {
        compact.lines = lines;
    } else {
        compact.log = Some((job.attempt_number, job.attempt.is_some()));
    }
    Ok(compact)
}

fn cached_list(
    state: &crate::State,
    job: &Job,
    host: &str,
) -> anyhow::Result<crate::http_views::CommonListRecord> {
    let mut compact = compact_list(state, job, host)?;
    if matches!(
        job.phase,
        wrq_runner::Phase::Queued | wrq_runner::Phase::Running
    ) {
        let mut detail = crate::http_views::job(state, job, host, true)?;
        if let Some(fields) = detail.as_object_mut() {
            fields.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "declared_cpus"
                        | "lent_move"
                        | "admitted_cpus"
                        | "attempt_number"
                        | "attempts"
                        | "attempt_started_at"
                        | "steps"
                        | "series"
                        | "last_output_s_ago"
                        | "peak_mem_gib"
                        | "oom_reason"
                        | "service"
                        | "sidecars"
                        | "tla"
                )
            });
        }
        compact.detail = Some(Box::new(crate::http_views::DetailFields {
            figures: crate::http_figures::Input::new(job),
            value: detail,
            last_output_at: job
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.last_output_at),
            timeout_secs: job
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.timeout_ms)
                .map(|ms| ms / 1000)
                .or_else(|| job.resume.as_ref().and_then(|resume| resume.timeout_secs)),
        }));
    }
    Ok(compact)
}

/// Records are rebuilt for dirty jobs only. A reader refreshes elapsed time and queue position
/// with `list_dynamic` and configuration-dependent figures with `list_config_figures`.
#[derive(Default)]
pub(crate) struct ListViewCache {
    views: Arc<BTreeMap<String, Arc<ListView>>>,
    initialized: bool,
}

impl ListViewCache {
    pub(crate) fn publish(&mut self, state: &mut crate::State, host: &str) -> ListSnapshot {
        let dirty = if self.initialized {
            state.jobs.take_dirty()
        } else {
            self.initialized = true;
            let _dirty = state.jobs.take_dirty();
            state.jobs.keys().cloned().collect()
        };
        for id in dirty {
            let views = Arc::make_mut(&mut self.views);
            if let Some(job) = state.jobs.get(&id) {
                let view = cached_list(state, job, host).map_err(|error| error.to_string());
                views.insert(id, Arc::new(view));
            } else {
                views.remove(&id);
            }
        }
        self.capture(state, host, None)
    }

    /// Host load, contact and queue state change independently of the job rows.
    pub(crate) fn capture(
        &self,
        state: &crate::State,
        host: &str,
        idle: Option<&ListSnapshot>,
    ) -> ListSnapshot {
        static PUBLICATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let captured_at = std::time::Instant::now();
        let (client_jobs, replay_jobs, http_indices, drain) = if let Some(previous) = idle {
            debug_assert!(previous.replay_jobs.is_empty());
            (
                Arc::clone(&previous.client_jobs),
                BTreeMap::new(),
                previous.http_indices.clone(),
                previous.drain.clone(),
            )
        } else {
            let (client, replay) = client_and_replay_jobs(&state.jobs);
            let drain =
                crate::drain_view::DrainSnapshot::capture(state).map_err(|error| error.to_string());
            (Arc::new(client), replay, None, drain)
        };
        let waiting = crate::client_waiting::capture(state, host, &drain, crate::service::now());
        let mut service_waits = state.service_waits.clone();
        if let Some(pool) = &state.pool {
            service_waits.extend(pool.waiting_ids().into_iter().filter_map(|id| {
                let reason = crate::image_admission::waiting(state.jobs.get(&id.to_string())?)?;
                Some((id, reason))
            }));
        }
        let order = state.waiting_ids();
        let head_waiting = order
            .first()
            .and_then(|id| crate::client_waiting::head_waiting(id, &waiting));
        let head_memory_split = order.first().and_then(|id| {
            crate::model::queued_memory_split(&state.ledger, state.pool.as_ref(), id)
        });
        ListSnapshot {
            captured_at,
            publication: PUBLICATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            duration_history: state.duration_history.clone(),
            legacy_ci: state.legacy_ci.clone(),
            drain,
            waiting,
            head_waiting,
            head_memory_split,
            elastic_targets: state.elastic_targets.clone(),
            peer_queues: state.peer_queues.clone(),
            steal_placeholders: state.peer_executor.placeholder_views(),
            service_waits,
            forge_names: crate::forge_adapter::ForgeNames::capture(state),
            host: host.to_owned(),
            jobs: self.views.clone(),
            client_jobs,
            replay_jobs,
            http_indices,
            recovering: None,
            recovery_checked: None,
            ledger: state.ledger.clone(),
            pool: state.pool.clone(),
            positions: order
                .into_iter()
                .enumerate()
                .map(|(index, id)| (id.to_string(), index + 1))
                .collect(),
        }
    }
}

fn client_and_replay_jobs(jobs: &Jobs) -> (Vec<Arc<Job>>, BTreeMap<String, Arc<Job>>) {
    let mut client = Vec::with_capacity(jobs.len());
    let mut replay = BTreeMap::new();
    for (id, job) in &jobs.jobs {
        client.push(Arc::clone(job));
        if matches!(
            job.phase,
            wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
        ) && job.outcome.is_none()
        {
            replay.insert(id.clone(), Arc::clone(job));
        }
    }
    (client, replay)
}
