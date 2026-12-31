#[test]
fn available_disk_reads_posix_linux_and_macos_blocks() {
    use crate::retention::available_disk;
    for text in [
        "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 1000 200 800 20% /path with spaces\n",
        "Filesystem 1024-blocks Used Available Capacity iused ifree %iused Mounted on\n/dev/disk3s5 1000 200 800 20% 100 900 10% /System/Volumes/Data\n",
    ] {
        assert_eq!(available_disk(text, true).unwrap(), 800 * 1024);
        available_disk(text, false).unwrap_err();
    }
    assert_eq!(available_disk("fs 1 1 0 100% /\n", true).unwrap(), 0);
}

#[test]
fn available_disk_rejects_missing_invalid_and_overflowing_blocks() {
    use crate::retention::available_disk;
    for text in [
        "",
        "Filesystem 1024-blocks Used Available Capacity Mounted on\n",
        "fs 1 1\n",
        "fs 1 1 nope 0% /\n",
        "fs 1 1 -1 0% /\n",
        "fs 1 1 18446744073709551615 0% /\n",
    ] {
        assert!(available_disk(text, true).is_err(), "{text}");
    }
}

pub(crate) fn attempt() -> crate::Attempt {
    crate::Attempt {
        forgejo_cleanup: None,
        forgejo_task: None,
        level_facts: Vec::new(),
        level_series: Vec::new(),
        checkpoint: None,
        checkpoint_bytes: None,
        expectation: None,
        facts: None,
        platforms: None,
        id: "j".into(),
        host: "h".into(),
        project_name: "wrq-h-j".into(),
        scratch_dir: None,
        tree: "/tree".into(),
        compose: "compose.yml".into(),
        env: wrq_core::JobEnv::default(),
        service: "job".into(),
        main_container_id: None,
        main_container_name: None,
        container_identities: None,
        source_project: "p".into(),
        source_worktree: "/p".into(),
        cpu_ids: vec![0],
        launched_in_tests_pool: false,
        placement_preparation: None,
        placement_prepare_until_ms: None,
        memory_limit: 1,
        phase: crate::Phase::Running,
        outcome: None,
        end: None,
        started_ms: 100,
        ended_ms: None,
        timeout_ms: 1000,
        boot_id: "boot".into(),
        outputs: Vec::new(),
        stop_reason: None,
        cap_stop_requested_ms: None,
        sent_stop_signal: None,
        frozen: false,
        overload_freeze: Default::default(),
        observed_instance: None,
        freeze_intent: None,
        unfreeze_ack: false,
        pause_requested: false,
        runner_stopped: false,
        built_images: Vec::new(),
        prepared_claim: None,
        prepared_create_settled: false,
        cleaned: false,
        written_bytes: None,
        write_counters: Default::default(),
        log_bytes: None,
        usage: crate::ResourceUse::default(),
        last_output_ms: None,
        steps: Vec::new(),
        diagnostics: Vec::new(),
        log: Vec::new(),
        next_log_sequence: 0,
        truncated_lines: Some(0),
        omitted: 0,
        seen: std::collections::BTreeMap::default(),
        log_cursors: std::collections::BTreeMap::new(),
        log_generations: std::collections::BTreeMap::new(),
        oom_reason: None,
    }
}

#[test]
fn an_attempt_without_the_new_fields_still_deserializes() {
    let mut old_state = serde_json::to_value(attempt()).unwrap();
    old_state
        .as_object_mut()
        .unwrap()
        .remove("container_identities");
    let restored: crate::Attempt = serde_json::from_value(old_state).unwrap();
    assert_eq!(restored.main_container_id, None);
    assert_eq!(restored.main_container_name, None);
    assert_eq!(restored.container_identities, None);
}

#[test]
fn an_attempt_with_only_main_identity_has_unknown_container_identities() {
    let mut old = attempt();
    old.main_container_id = Some("main-id".into());
    old.main_container_name = Some("main-name".into());
    let mut json = serde_json::to_value(old).unwrap();
    json.as_object_mut().unwrap().remove("container_identities");
    let restored: crate::Attempt = serde_json::from_value(json).unwrap();
    assert_eq!(restored.main_container_id.as_deref(), Some("main-id"));
    assert_eq!(restored.container_identities, None);
}

#[test]
fn the_new_fields_round_trip() {
    let mut original = attempt();
    original.main_container_id = Some("container-id".into());
    original.main_container_name = Some("container-name".into());
    let restored: crate::Attempt =
        serde_json::from_str(&serde_json::to_string(&original).unwrap()).unwrap();
    assert_eq!(restored.main_container_id, original.main_container_id);
    assert_eq!(restored.main_container_name, original.main_container_name);
}

// r[verify storage.log-expiry]
#[test]
fn only_old_cleaned_finished_attempts_are_eligible() {
    use crate::{retention::evict, Phase};
    let eligible = |attempt: &crate::Attempt, now, age| {
        evict(
            attempt,
            wrq_core::UnixMillis::from_millis(now),
            std::time::Duration::from_millis(age),
        )
    };
    let mut a = attempt();
    assert!(!eligible(&a, 1000, 100));
    a.phase = Phase::Ended;
    a.ended_ms = Some(900);
    assert!(!eligible(&a, 1000, 100));
    a.cleaned = true;
    a.built_images.push("sha256:pending".into());
    assert!(!eligible(&a, 1000, 100));
    a.built_images.clear();
    assert!(eligible(&a, 1000, 100));
    assert!(!eligible(&a, 1000, 101));
    assert!(!eligible(&a, 899, 0));
    a.ended_ms = None;
    assert!(!eligible(&a, 1000, 100));
}

// r[verify jobs.orphan-grace]
#[test]
fn orphan_grace_active_and_persistent_exclusions() {
    let ms = wrq_core::UnixMillis::from_millis;
    let grace = std::time::Duration::from_millis(100);
    let labels = serde_json::json!({"wrq.job":"j", "wrq.created":"100"});
    assert!(orphan(
        Some(&labels),
        &BTreeSet::new(),
        &BTreeMap::new(),
        ms(200),
        grace
    ));
    assert!(!orphan(
        Some(&labels),
        &BTreeSet::new(),
        &BTreeMap::new(),
        ms(199),
        grace
    ));
    assert!(!orphan(
        Some(&labels),
        &BTreeSet::from(["j"]),
        &BTreeMap::new(),
        ms(200),
        grace
    ));
    assert!(!orphan(
        None,
        &BTreeSet::new(),
        &BTreeMap::new(),
        ms(200),
        grace
    ));
    // An ended job's grace counts from its end when that is later than the object's creation.
    let ended = BTreeMap::from([("j", ms(150))]);
    assert!(!orphan(
        Some(&labels),
        &BTreeSet::new(),
        &ended,
        ms(249),
        grace
    ));
    assert!(orphan(
        Some(&labels),
        &BTreeSet::new(),
        &ended,
        ms(250),
        grace
    ));
    // Unlike attempt eviction, orphan age saturates to zero for a future creation time.
    assert!(orphan(
        Some(&labels),
        &BTreeSet::new(),
        &ended,
        ms(99),
        std::time::Duration::ZERO
    ));
    let before = BTreeMap::from([("j", ms(50))]);
    assert!(orphan(
        Some(&labels),
        &BTreeSet::new(),
        &before,
        ms(200),
        grace
    ));
    assert!(!orphan(
        Some(&serde_json::json!({})),
        &BTreeSet::new(),
        &BTreeMap::new(),
        ms(200),
        grace
    ));
    assert!(!orphan(
        Some(&serde_json::json!({"wrq.job":"j"})),
        &BTreeSet::new(),
        &BTreeMap::new(),
        ms(200),
        grace
    ));
    assert!(!orphan(
        Some(&serde_json::json!({"wrq.persistent":"true"})),
        &BTreeSet::new(),
        &BTreeMap::new(),
        ms(200),
        grace
    ));
}

/// One Docker object of a fake daemon, with the labels it carries (image labels use `wrq.image.`).
struct Object {
    kind: &'static str,
    id: &'static str,
    labels: Value,
}

type RemoveVolume = Box<dyn Fn(&str) + Send>;

/// A fake Docker daemon that holds objects and records removals. A `generous` listing returns
/// every wrq object of the kind, the worst a listing can do: the sweep must verify labels itself.
pub(crate) struct Fake {
    objects: Vec<Object>,
    generous: bool,
    removed: RefCell<Vec<String>>,
    remove_volume: Option<RemoveVolume>,
    volume_error: Option<String>,
    volume_inspections: RefCell<VecDeque<Result<Value>>>,
    pub(crate) images: RefCell<Vec<ImageInfo>>,
    pub(crate) used_images: BTreeSet<String>,
    pub(crate) fail_image: Option<String>,
    pub(crate) vanished_image: Option<String>,
    pub(crate) referenced_images: BTreeSet<String>,
    pub(crate) fail_used_after_removal: bool,
    pub(crate) fail_dangling_after_removal: bool,
}

impl Fake {
    fn new(generous: bool, objects: Vec<Object>) -> Self {
        Self {
            objects,
            generous,
            removed: RefCell::default(),
            remove_volume: None,
            volume_error: None,
            volume_inspections: RefCell::default(),
            images: RefCell::default(),
            used_images: BTreeSet::new(),
            fail_image: None,
            vanished_image: None,
            referenced_images: BTreeSet::new(),
            fail_used_after_removal: false,
            fail_dangling_after_removal: false,
        }
    }

    pub(crate) fn empty() -> Self {
        Self::new(false, Vec::new())
    }

    fn removed(&self) -> Vec<String> {
        let mut removed = self.removed.borrow().clone();
        removed.sort();
        removed
    }
}

impl Docker for Fake {
    fn list_images(&self) -> Result<Vec<ImageInfo>> {
        Ok(self.images.borrow().clone())
    }
    fn dangling_images(&self) -> Result<BTreeSet<String>> {
        if self.fail_dangling_after_removal && self.images.borrow().len() < 3 {
            return Err(Error::Docker("dangling listing failed".into()));
        }
        Ok(self
            .images
            .borrow()
            .iter()
            .filter(|image| image.repo_tags.is_empty() && image.repo_digests.is_empty())
            .map(|image| image.id.clone())
            .collect())
    }
    fn images_in_use(&self) -> Result<BTreeSet<String>> {
        if self.fail_used_after_removal && self.images.borrow().len() < 3 {
            return Err(Error::Docker("used listing failed".into()));
        }
        Ok(self.used_images.clone())
    }
    fn untag_image(&self, reference: &str) -> Result<()> {
        let mut images = self.images.borrow_mut();
        let index = images
            .iter()
            .position(|image| image.repo_tags.iter().any(|tag| tag == reference))
            .ok_or_else(|| Error::Docker("no such image".into()))?;
        let image = images
            .get_mut(index)
            .ok_or_else(|| Error::Docker("no such image".into()))?;
        if self.fail_image.as_deref() == Some(&image.id) {
            return Err(Error::Docker("injected failure".into()));
        }
        image.repo_tags.retain(|tag| tag != reference);
        if image.repo_tags.is_empty() && !self.referenced_images.contains(&image.id) {
            images.remove(index);
        }
        Ok(())
    }
    fn remove_image_by_id(&self, id: &str) -> Result<ImageRemoval> {
        if self.fail_image.as_deref() == Some(id) {
            return Err(Error::Docker("injected failure".into()));
        }
        if self.vanished_image.as_deref() == Some(id) {
            return Ok(ImageRemoval::NotFound);
        }
        let mut images = self.images.borrow_mut();
        if images.iter().any(|image| {
            image.id == id && (image.repo_tags.len() > 1 || self.used_images.contains(id))
        }) {
            return Err(Error::Docker("image is in use or has multiple tags".into()));
        }
        let before = images.len();
        images.retain(|image| image.id != id);
        Ok(if images.len() == before {
            ImageRemoval::NotFound
        } else {
            ImageRemoval::Removed
        })
    }
    fn wait_container(&self, _name: &str) -> Result<crate::docker::WaitHandle> {
        Err(Error::Docker(
            "wait not implemented for retention test".into(),
        ))
    }

    fn list_runner(&self, kind: &str, runner: &str, job: Option<&str>) -> Result<Vec<String>> {
        let (key, job_key) = if kind == "image" {
            ("wrq.image.runner", "wrq.image.job")
        } else {
            ("wrq.runner", "wrq.job")
        };
        Ok(self
            .objects
            .iter()
            .filter(|o| {
                o.kind == kind
                    && (self.generous
                        || (o.labels[key] == runner
                            && job.is_none_or(|job| o.labels[job_key] == job)))
            })
            .map(|o| o.id.to_owned())
            .collect())
    }

    fn list_label(&self, kind: &str, key: &str, value: &str) -> Result<Vec<String>> {
        Ok(self
            .objects
            .iter()
            .filter(|o| o.kind == kind && (self.generous || o.labels[key] == value))
            .map(|o| o.id.to_owned())
            .collect())
    }

    fn inspect(&self, kind: &str, id: &str) -> Result<Value> {
        if kind == "volume" {
            if let Some(labels) = self.volume_inspections.borrow_mut().pop_front() {
                return labels.map(|labels| json!([{"Labels": labels}]));
            }
        }
        if kind == "image" {
            if let Some(image) = self
                .images
                .borrow()
                .iter()
                .find(|image| image.id == id || image.repo_tags.iter().any(|tag| tag == id))
            {
                return Ok(
                    json!([{ "Id": image.id, "Size": image.size, "Created": image.created, "RepoTags": image.repo_tags, "RepoDigests": image.repo_digests, "Config": {"Labels": image.labels} }]),
                );
            }
        }
        let object = self.objects.iter().find(|o| o.kind == kind && o.id == id);
        let labels = object
            .map(|o| o.labels.clone())
            .ok_or_else(|| Error::Docker(format!("Error: No such {kind}: {id}")))?;
        Ok(if kind == "container" || kind == "image" {
            json!([{"Config": {"Labels": labels}}])
        } else {
            json!([{"Labels": labels}])
        })
    }

    fn remove(&self, kind: &str, id: &str) -> Result<()> {
        if let Some(error) = self.volume_error.as_ref().filter(|_| kind == "volume") {
            return Err(Error::Docker(error.clone()));
        }
        if let Some(remove) = self.remove_volume.as_ref().filter(|_| kind == "volume") {
            remove(id);
        }
        self.removed.borrow_mut().push(format!("{kind} {id}"));
        Ok(())
    }

    fn remove_image(&self, id: &str, _claims: &crate::Claims) -> Result<bool> {
        if self.used_images.contains(id) {
            return Ok(false);
        }
        self.removed.borrow_mut().push(format!("image {id}"));
        Ok(true)
    }
}

#[test]
fn fake_image_table_preserves_other_tags_and_reports_missing_ids() {
    let daemon = Fake::new(false, vec![]);
    daemon.images.borrow_mut().push(ImageInfo {
        id: "sha256:one".into(),
        size: 0,
        created: None,
        repo_tags: vec!["wrq:one".into(), "wrq:two".into()],
        repo_digests: Vec::new(),
        labels: BTreeMap::new(),
    });
    assert!(daemon.remove_image_by_id("sha256:one").is_err());
    assert_eq!(daemon.list_images().unwrap().len(), 1);
    daemon.untag_image("wrq:one").unwrap();
    assert_eq!(daemon.list_images().unwrap()[0].repo_tags, ["wrq:two"]);
    assert_eq!(
        daemon.remove_image_by_id("missing").unwrap(),
        ImageRemoval::NotFound
    );
    let mut daemon = daemon;
    daemon.used_images.insert("sha256:one".into());
    assert!(daemon.remove_image_by_id("sha256:one").is_err());
    assert_eq!(daemon.list_images().unwrap().len(), 1);
    daemon.used_images.clear();
    assert_eq!(
        daemon.remove_image_by_id("sha256:one").unwrap(),
        ImageRemoval::Removed
    );
}

const ME: &str = "aaaaaaaaaaaaaaaa";

const OTHER: &str = "bbbbbbbbbbbbbbbb";

fn labels(runner: Option<&str>, host: &str, job: &str) -> Value {
    let mut labels = json!({"wrq.managed": "true", "wrq.component": "job",
        "wrq.created": "1", "wrq.job": job, "wrq.host": host});
    if let Some(runner) = runner {
        labels["wrq.runner"] = runner.into();
    }
    labels
}

fn image_labels(runner: Option<&str>, host: &str, job: &str) -> Value {
    let mut labels = json!({"wrq.managed": "true", "wrq.image.created": "1",
        "wrq.image.job": job, "wrq.image.host": host});
    if let Some(runner) = runner {
        labels["wrq.image.runner"] = runner.into();
    }
    labels
}

/// The resources of two runners that share the host name `host1`, all old enough to be orphans.
fn two_runners() -> Vec<Object> {
    let mut objects = Vec::new();
    for (runner, suffix) in [(ME, "mine"), (OTHER, "theirs")] {
        for (kind, id) in [
            ("container", "container"),
            ("network", "network"),
            ("volume", "volume"),
        ] {
            let id: &'static str = Box::leak(format!("{id}-{suffix}").into_boxed_str());
            objects.push(Object {
                kind,
                id,
                labels: labels(Some(runner), "host1", suffix),
            });
        }
    }
    objects
}

fn runner_of(root: &tempfile::TempDir, instance: &str) -> Runner {
    Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        builds: crate::Builds::new(root.path(), instance, 512),
        root: root.path().into(),
        config: RunnerConfig {
            host: "host1".into(),
            ..RunnerConfig::default()
        },
        instance: instance.into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        configured_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
    }
}
