use crate::{
    docker::{Docker, ImageInfo, ImageRemoval},
    retention::{orphan, owned},
    runner::Result,
    Error, Runner, RunnerConfig,
};
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
};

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

#[test]
fn only_old_cleaned_finished_attempts_are_eligible() {
    use crate::{retention::evict, Phase};
    let mut a = attempt();
    assert!(!evict(&a, 1000, 100));
    a.phase = Phase::Ended;
    a.ended_ms = Some(900);
    assert!(!evict(&a, 1000, 100));
    a.cleaned = true;
    a.built_images.push("sha256:pending".into());
    assert!(!evict(&a, 1000, 100));
    a.built_images.clear();
    assert!(evict(&a, 1000, 100));
    assert!(!evict(&a, 1000, 101));
    assert!(!evict(&a, 899, 0));
    a.ended_ms = None;
    assert!(!evict(&a, 1000, 100));
}

#[test]
fn orphan_grace_active_and_persistent_exclusions() {
    let labels = serde_json::json!({"wrq.job":"j", "wrq.created":"100"});
    assert!(orphan(
        Some(&labels),
        &BTreeSet::new(),
        &BTreeMap::new(),
        200,
        100
    ));
    assert!(!orphan(
        Some(&labels),
        &BTreeSet::new(),
        &BTreeMap::new(),
        199,
        100
    ));
    assert!(!orphan(
        Some(&labels),
        &BTreeSet::from(["j"]),
        &BTreeMap::new(),
        200,
        100
    ));
    assert!(!orphan(None, &BTreeSet::new(), &BTreeMap::new(), 200, 100));
    // An ended job's grace counts from its end when that is later than the object's creation.
    let ended = BTreeMap::from([("j", 150)]);
    assert!(!orphan(Some(&labels), &BTreeSet::new(), &ended, 249, 100));
    assert!(orphan(Some(&labels), &BTreeSet::new(), &ended, 250, 100));
    let before = BTreeMap::from([("j", 50)]);
    assert!(orphan(Some(&labels), &BTreeSet::new(), &before, 200, 100));
    assert!(!orphan(
        Some(&serde_json::json!({})),
        &BTreeSet::new(),
        &BTreeMap::new(),
        200,
        100
    ));
    assert!(!orphan(
        Some(&serde_json::json!({"wrq.job":"j"})),
        &BTreeSet::new(),
        &BTreeMap::new(),
        200,
        100
    ));
    assert!(!orphan(
        Some(&serde_json::json!({"wrq.persistent":"true"})),
        &BTreeSet::new(),
        &BTreeMap::new(),
        200,
        100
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

/// The resources of two runners that share the host name `pve`, all old enough to be orphans.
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
                labels: labels(Some(runner), "pve", suffix),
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
            host: "pve".into(),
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

#[test]
fn project_without_prepared_images_needs_no_name_claim() {
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    assert!(runner
        .claim_prepared_project("new", &crate::PreparedImages::default())
        .unwrap());
    assert!(docker.calls().is_empty());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one staged deletion checks both starts against the same name fence"
)]
fn orphan_volume_deletion_excludes_only_starts_reusing_its_name() {
    use std::{fs, sync::mpsc, thread, time::Duration};
    const NAME: &str = "wrq-reused";
    const BOUND: Duration = Duration::from_secs(2);
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut runner = runner_of(&root, ME);
    runner.config.shared_volumes = vec!["other-key".into()];
    assert_eq!(
        docker
            .docker(&[
                "volume",
                "create",
                "--label",
                &format!("wrq.runner={ME}"),
                "--label",
                "wrq.job=old",
                NAME,
            ])
            .code,
        0
    );
    let tree = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        tree.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: ['true']\n",
    )
    .unwrap();
    let reused = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        reused.path().join("compose.yml"),
        format!("services:\n  job:\n    image: alpine\n    command: ['true']\n    volumes: ['other-key:/data']\nvolumes:\n  other-key:\n    external: true\n    name: {NAME}\n"),
    )
    .unwrap();
    let declaration = "[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n";
    let plain = wrq_core::JobFile::parse(declaration).unwrap();
    let mounted =
        wrq_core::JobFile::parse(&format!("{declaration}volumes=['other-key']\n")).unwrap();
    let (deleting, deletion) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (started, unrelated) = mpsc::channel();
    let (trying, trying_claim) = mpsc::channel();
    let (claimed, claim) = mpsc::channel();
    let runner = &runner;
    thread::scope(|scope| {
        let upkeep = scope.spawn(move || {
            let mut daemon = Fake::new(
                false,
                vec![Object {
                    kind: "volume",
                    id: NAME,
                    labels: labels(Some(ME), "pve", "old"),
                }],
            );
            daemon.remove_volume = Some(Box::new(move |name| {
                deleting.send(()).unwrap();
                released.recv_timeout(BOUND * 2).unwrap();
                // Use the engine's answer: creation may already have attached the old name
                // on the red path, in which case the engine refuses the attempted deletion.
                let _result = crate::docker::remove("volume", name);
            }));
            runner.sweep_with(&daemon, &[]).unwrap();
        });
        deletion.recv_timeout(BOUND).unwrap();
        let tree = tree.path();
        scope.spawn(move || {
            let result = runner.start(crate::RunRequest {
                id: "unrelated",
                tree,
                job: plain.job("sample").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "test",
                owner: None,
                tests_pool: None,
            });
            started.send(result).unwrap();
        });
        let start = unrelated.recv_timeout(BOUND);
        let reused = reused.path();
        scope.spawn(move || {
            trying.send(()).unwrap();
            claimed
                .send(runner.start(crate::RunRequest {
                    id: "new",
                    tree: reused,
                    job: mounted.job("sample").unwrap(),
                    cpu_ids: &[0],
                    args: &[],
                    project: "test",
                    worktree: "test",
                    owner: None,
                    tests_pool: None,
                }))
                .unwrap();
        });
        trying_claim.recv_timeout(BOUND).unwrap();
        let early = claim.recv_timeout(Duration::from_millis(250));
        release.send(()).unwrap();
        upkeep.join().unwrap();
        let (blocked, attached) = match early {
            Ok(attached) => (false, attached.unwrap()),
            Err(_) => (true, claim.recv_timeout(BOUND).unwrap().unwrap()),
        };
        assert_eq!(start.unwrap().unwrap().phase, crate::Phase::Running);
        let ended = runner.poll("unrelated").unwrap();
        assert!(ended.cleaned);
        assert_eq!(ended.outcome, Some(crate::Outcome::Passed));
        assert_eq!(attached.phase, crate::Phase::Running);
        let container = attached.main_container_id.as_deref().unwrap();
        let mounts: Value =
            serde_json::from_str(&docker.docker(&["inspect", container]).text()).unwrap();
        assert!(mounts
            .pointer("/0/Mounts")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .any(|mount| mount["Name"] == NAME));
        assert!(runner.poll("new").unwrap().cleaned);
        if docker
            .docker(&["volume", "ls", "--quiet"])
            .text()
            .lines()
            .any(|name| name == NAME)
        {
            assert_eq!(docker.docker(&["volume", "rm", NAME]).code, 0);
        }
        assert!(
            blocked,
            "resolved Compose attachment reused the name before deletion finished"
        );
    });
}

#[test]
fn uncertain_volume_removal_prevents_reuse_for_the_runner_process() {
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: "reused",
            labels: labels(Some(ME), "pve", "old"),
        }],
    );
    daemon.volume_error = Some("volume removal reply lost".into());
    assert!(runner
        .sweep_with(&daemon, &[])
        .unwrap_err()
        .to_string()
        .contains("reply lost"));
    // Later upkeep must not send another removal for the unsettled name either.
    runner.sweep_with(&daemon, &[]).unwrap();
    let prepared = crate::PreparedImages {
        project: "reused".into(),
        keys: BTreeMap::from([("job".into(), "key".into())]),
        ..Default::default()
    };
    let result = runner.claim_prepared_project("new", &prepared);
    if result.as_ref().is_ok_and(|&claimed| claimed) {
        assert_eq!(docker.docker(&["volume", "rm", "reused"]).code, 0);
    }
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("waiting for a volume removal to settle"));
}

#[test]
fn teardown_waits_for_volume_removal_to_settle() {
    assert!(!crate::docker::volume_in_use(
        "backing",
        &Error::Io(std::io::ErrorKind::TimedOut.into()),
    ));
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut ended = attempt();
    ended.phase = crate::Phase::Ended;
    std::fs::create_dir(runner.directory(&ended.id)).unwrap();
    let scratch = crate::ScratchDirs::new(root.path(), ME).unwrap();
    let backing = scratch
        .prepare(&ended.project_name, &ended.id, "data")
        .unwrap();
    ended.scratch_dir = backing.parent().map(std::path::Path::to_path_buf);
    runner.save(&ended).unwrap();
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: "backing",
            labels: labels(Some(ME), &ended.host, &ended.id),
        }],
    );
    for refusal in [
        "docker volume rm backing: Error response from daemon: remove backing: volume is in use - [attached]",
        "docker volume rm backing: Error: volume backing is being used by the following container(s): attached: volume is being used",
    ] {
        daemon.volume_error = Some(refusal.into());
        runner.cleanup_with(&daemon, &mut ended).unwrap();
        assert!(backing.is_dir());
        assert!(!runner.attempt(&ended.id).unwrap().cleaned);
    }
    // Both in-use replies were settled: the runner tries removal again and sees the new loss.
    daemon.volume_error = Some("volume removal reply lost".into());
    let error = runner.cleanup_with(&daemon, &mut ended).unwrap_err();
    assert!(error.to_string().contains("reply lost"), "{error}");
    daemon.volume_error = None;
    runner.cleanup_with(&daemon, &mut ended).unwrap();
    assert!(backing.is_dir());
    assert!(!runner.attempt(&ended.id).unwrap().cleaned);
    assert!(daemon.removed().is_empty());
    // A subsequent inventory that proves the volume is gone permits the rest of teardown.
    runner.cleanup_with(&Fake::empty(), &mut ended).unwrap();
    assert!(!backing.exists());
    assert!(runner.attempt(&ended.id).unwrap().cleaned);
}

#[test]
fn reserved_compose_volume_name_is_redacted_from_the_saved_start_error() {
    const PRIVATE: &str = "private-cache-name";
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: PRIVATE,
            labels: labels(Some(ME), "pve", "old"),
        }],
    );
    daemon.volume_error = Some("volume removal reply lost".into());
    runner.sweep_with(&daemon, &[]).unwrap_err();
    assert_eq!(fake.docker(&["volume", "create", PRIVATE]).code, 0);
    std::fs::write(tree.path().join("compose.yml"), "services:\n  job:\n    image: alpine\n    volumes: ['cache:/data']\nvolumes:\n  cache:\n    external: true\n    name: ${CACHE_NAME}\n").unwrap();
    let job = wrq_core::JobFile::parse(&format!("[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n[jobs.sample.env]\nCACHE_NAME='{PRIVATE}'\n")).unwrap();
    let start = runner
        .start(crate::RunRequest {
            id: "new",
            tree: tree.path(),
            job: job.job("sample").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let saved = runner.attempt("new").unwrap();
    assert_eq!(fake.docker(&["volume", "rm", PRIVATE]).code, 0);
    for attempt in [start, saved] {
        let Some(crate::Outcome::Error(message)) = attempt.outcome else {
            panic!("expected a refused start")
        };
        assert!(message.contains("removal to settle"), "{message}");
        assert!(!message.contains(PRIVATE), "{message}");
    }
}

#[test]
fn orphan_network_sweep_removes_only_the_full_ids_in_its_inventory() {
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let create = |name| {
        let output = docker.docker(&[
            "network",
            "create",
            "--label",
            &format!("wrq.runner={ME}"),
            "--label",
            "wrq.host=pve",
            "--label",
            "wrq.job=old",
            "--label",
            "wrq.created=0",
            name,
        ]);
        assert_eq!(output.code, 0);
        output.text().trim().to_owned()
    };
    let old = create("old-network");
    let mut late = None;
    runner
        .maintain_with_builds_observed(None, &BTreeSet::new(), |stage| {
            if stage == "network inventory" {
                late = Some(create("late-network"));
            }
        })
        .unwrap();
    let late = late.unwrap();
    assert_eq!(
        docker
            .docker(&["network", "ls", "--quiet", "--no-trunc"])
            .text()
            .trim(),
        late
    );
    let removals = docker
        .calls()
        .into_iter()
        .filter(|call| call.starts_with("network rm "))
        .collect::<Vec<_>>();
    assert_eq!(removals, [format!("network rm {old}")]);
    assert_eq!(docker.docker(&["network", "rm", &late]).code, 0);
}

#[test]
fn forgejo_recovery_keeps_a_replacement_volume_at_a_saved_name() {
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut ended = attempt();
    ended.phase = crate::Phase::Ended;
    ended.outcome = Some(crate::Outcome::Passed);
    assert_eq!(docker.docker(&["volume", "create", "replacement"]).code, 0);
    let info = docker.docker(&["volume", "inspect", "replacement"]);
    let creation: Value = serde_json::from_slice(&info.stdout).unwrap();
    let created_at = creation.pointer("/0/CreatedAt").unwrap().as_str().unwrap();
    assert!(!created_at.is_empty());
    ended.forgejo_cleanup = Some(crate::model::CiTaskCleanup {
        prepared: true,
        no_task_reported: Some(false),
        volumes: vec![crate::model::CiTaskVolume {
            name: "replacement".into(),
            created_at: created_at.into(),
            container: "task".into(),
            removable: true,
            removed: false,
        }],
        ..Default::default()
    });
    std::fs::create_dir(runner.directory(&ended.id)).unwrap();
    runner.cleanup_ci_tasks(&mut ended).unwrap();
    assert_eq!(
        docker.docker(&["volume", "rm", "replacement"]).code,
        0,
        "replacement was deleted by recovery"
    );
    assert!(!ended.forgejo_cleanup.unwrap().volumes[0].removed);
}

#[test]
fn recovery_checks_the_saved_identity_before_polling() {
    use std::{fs, os::unix::fs::symlink};
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut saved = attempt();
    saved.phase = crate::Phase::Ended;
    saved.cleaned = true;
    fs::create_dir(runner.directory(&saved.id)).unwrap();
    runner.save(&saved).unwrap();
    let old_dir = runner.directory("old");
    symlink(runner.directory(&saved.id), &old_dir).unwrap();
    let entries = runner
        .list_attempts_from(vec!["old".into()], None, |_| {}, |_, _, _| {})
        .unwrap();
    assert!(
        matches!(&entries[..], [crate::retention::ListedAttempt::Unreadable { error, .. }] if error.contains("is a symlink"))
    );
    fs::remove_file(&old_dir).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('old', 'Ended', 1, 0, 0, 1, ?1)",
        [serde_json::to_string(&saved).unwrap()],
    )
    .unwrap();
    let entries = runner
        .list_attempts_from(vec!["old".into()], None, |_| {}, |_, _, _| {})
        .unwrap();
    assert!(
        matches!(&entries[..], [crate::retention::ListedAttempt::Unreadable { error, .. }] if error.contains("mismatched attempt id"))
    );
    assert!(docker.calls().is_empty());
}

#[test]
fn name_removal_needs_a_successful_current_volume_inspection() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let daemon = Fake::empty();
    assert_eq!(
        runner
            .remove_named_volume(&daemon, "gone", |_| panic!("missing volume"))
            .unwrap(),
        crate::retention::VolumeRemoval::Skipped,
    );
    daemon
        .volume_inspections
        .borrow_mut()
        .push_back(Err(Error::Docker("inspection lost".into())));
    let error = runner
        .remove_named_volume(&daemon, "unknown", |_| panic!("unreadable volume"))
        .unwrap_err();
    assert!(error.to_string().contains("inspection lost"));
    assert!(daemon.removed().is_empty());
}

#[test]
fn orphan_sweep_spares_a_volume_whose_owner_changed_after_inventory() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let old = labels(Some(ME), "pve", "old");
    let new = labels(Some(ME), "pve", "new");
    let daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: "reused",
            labels: old.clone(),
        }],
    );
    daemon
        .volume_inspections
        .replace(VecDeque::from([Ok(old), Ok(new)]));
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.removed(), Vec::<String>::new());
}

#[test]
fn orphan_sweep_spares_an_attempt_not_yet_in_the_snapshot() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mount = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_JOB_LOG_MOUNT", mount.path());
    let mut runner = runner_of(&root, ME);
    runner.job_logs =
        crate::job_logs::JobLogs::open(ME, &wrq_core::LogPolicy::default().dir).unwrap();
    let live = attempt();
    std::fs::create_dir(runner.directory(&live.id)).unwrap();
    runner.save(&live).unwrap();
    let mounted = mount.path().join(ME);
    let logs = mounted.join(&live.id);
    let unrelated = mounted.join("not_an_attempt");
    let orphan = mounted.join("orphan");
    for path in [&logs, &unrelated, &orphan] {
        std::fs::create_dir(path).unwrap();
    }
    let daemon = Fake::new(
        false,
        vec![Object {
            kind: "container",
            id: "just-started",
            labels: labels(Some(ME), "pve", &live.id),
        }],
    );
    runner.sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.removed(), Vec::<String>::new());
    assert!(logs.is_dir());
    assert!(unrelated.is_dir());
    assert!(!orphan.exists());
}

#[test]
fn orphan_sweep_rejects_unsafe_attempt_state_found_after_inventory() {
    use std::{fs, os::unix::fs::symlink};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let saved = attempt();
    fs::create_dir(runner.directory(&saved.id)).unwrap();
    runner.save(&saved).unwrap();
    let path = runner.directory("old");
    let daemon = Fake::new(
        false,
        vec![Object {
            kind: "container",
            id: "orphan",
            labels: labels(Some(ME), "pve", "old"),
        }],
    );
    symlink(runner.directory(&saved.id), &path).unwrap();
    let error = runner.sweep_with(&daemon, &[]).unwrap_err();
    assert!(error.to_string().contains("is a symlink"));
    fs::remove_file(&path).unwrap();
    fs::write(&path, "not an attempt directory").unwrap();
    let error = runner.sweep_with(&daemon, &[]).unwrap_err();
    assert!(error.to_string().contains("read attempt state"));
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES ('old', 'Ended', 1, 0, 0, 1, ?1)",
        [serde_json::to_string(&saved).unwrap()],
    )
    .unwrap();
    let error = runner.sweep_with(&daemon, &[]).unwrap_err();
    assert!(error.to_string().contains("mismatched attempt id"));
    assert_eq!(daemon.removed(), Vec::<String>::new());
}

#[test]
fn orphan_sweep_updates_only_the_ended_attempts_proven_images() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut ended = attempt();
    ended.phase = crate::Phase::Ended;
    ended.ended_ms = Some(1);
    ended.built_images = vec!["removed".into(), "missing".into(), "in-use".into()];
    std::fs::create_dir(runner.directory(&ended.id)).unwrap();
    runner.save(&ended).unwrap();
    let mut daemon = Fake::new(
        false,
        ["removed", "ambiguous", "in-use"]
            .into_iter()
            .map(|id| Object {
                kind: "image",
                id,
                labels: image_labels(Some(ME), "pve", &ended.id),
            })
            .collect(),
    );
    daemon.used_images.insert("in-use".into());
    let mut expired = ended.clone();
    expired.id = "expired".into();
    runner
        .sweep_with(&daemon, &[ended.clone(), expired])
        .unwrap();
    assert_eq!(daemon.removed(), ["image removed"]);
    let state = runner.attempt(&ended.id).unwrap();
    assert_eq!(state.built_images, ["in-use"]);
    assert!(state
        .diagnostics
        .iter()
        .any(|message| message.contains("ambiguous, left in place")));
}

#[test]
fn maintenance_sweeps_orphan_scratch_after_runner_restart() {
    let root = tempfile::tempdir().unwrap();
    let scratch_root = tempfile::tempdir().unwrap();
    let old = crate::ScratchDirs::new(scratch_root.path(), ME).unwrap();
    let mut live = attempt();
    live.scratch_dir = Some(
        old.prepare(&live.project_name, &live.id, "target")
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf(),
    );
    let orphan = old.prepare("old", "orphan", "target").unwrap();
    let mut runner = runner_of(&root, ME);
    runner.scratch = Some(crate::ScratchDirs::new(scratch_root.path(), ME).unwrap());
    runner.sweep_with(&Fake::empty(), &[live.clone()]).unwrap();
    assert!(live.scratch_dir.unwrap().is_dir());
    assert!(!orphan.exists());
}

#[test]
fn orphan_scratch_survives_a_deferred_volume_removal_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let scratch_root = tempfile::tempdir().unwrap();
    let old = crate::ScratchDirs::new(scratch_root.path(), ME).unwrap();
    let backing = old.prepare("old", "orphan", "data").unwrap();
    let data = backing.join("kept");
    std::fs::write(&data, "mounted data").unwrap();
    drop(old);
    let mut runner = runner_of(&root, ME);
    runner.scratch = Some(crate::ScratchDirs::new(scratch_root.path(), ME).unwrap());
    assert!(!runner.directory("orphan").exists());
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: "backing",
            labels: labels(Some(ME), "pve", "orphan"),
        }],
    );
    daemon.volume_error = Some("docker volume rm backing: Error response from daemon: remove backing: volume is in use - [other-container]".into());
    runner.sweep_with(&daemon, &[]).unwrap();
    assert!(daemon.removed().is_empty());
    assert_eq!(
        std::fs::read_to_string(&data).as_deref().ok(),
        Some("mounted data")
    );

    daemon.volume_error = None;
    runner.sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.removed(), ["volume backing"]);
    assert!(!backing.exists());
}

#[test]
fn maintenance_keeps_scratch_until_ended_attempt_is_cleaned() {
    let root = tempfile::tempdir().unwrap();
    let scratch_root = tempfile::tempdir().unwrap();
    let old = crate::ScratchDirs::new(scratch_root.path(), ME).unwrap();
    let mut ended = attempt();
    ended.phase = crate::Phase::Ended;
    ended.scratch_dir = Some(
        old.prepare(&ended.project_name, &ended.id, "target")
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf(),
    );
    let path = ended.scratch_dir.clone().unwrap();
    let mut runner = runner_of(&root, ME);
    runner.scratch = Some(crate::ScratchDirs::new(scratch_root.path(), ME).unwrap());
    runner.sweep_with(&Fake::empty(), &[ended.clone()]).unwrap();
    assert!(path.is_dir());
    ended.cleaned = true;
    runner.sweep_with(&Fake::empty(), &[ended]).unwrap();
    assert!(!path.exists());
}

#[test]
fn sweep_continues_when_a_ci_container_disappears_before_its_creation_inspect() {
    struct Vanishing {
        inner: Fake,
        inspections: RefCell<u32>,
        error: &'static str,
    }
    impl Docker for Vanishing {
        fn list_images(&self) -> Result<Vec<ImageInfo>> {
            self.inner.list_images()
        }
        fn dangling_images(&self) -> Result<BTreeSet<String>> {
            self.inner.dangling_images()
        }
        fn images_in_use(&self) -> Result<BTreeSet<String>> {
            self.inner.images_in_use()
        }
        fn untag_image(&self, reference: &str) -> Result<()> {
            self.inner.untag_image(reference)
        }
        fn remove_image_by_id(&self, id: &str) -> Result<ImageRemoval> {
            self.inner.remove_image_by_id(id)
        }
        fn wait_container(&self, name: &str) -> Result<crate::docker::WaitHandle> {
            self.inner.wait_container(name)
        }
        fn list_runner(&self, kind: &str, runner: &str, job: Option<&str>) -> Result<Vec<String>> {
            self.inner.list_runner(kind, runner, job)
        }
        fn list_label(&self, kind: &str, key: &str, value: &str) -> Result<Vec<String>> {
            self.inner.list_label(kind, key, value)
        }
        fn inspect(&self, kind: &str, id: &str) -> Result<Value> {
            if id == "vanishing" {
                let mut count = self.inspections.borrow_mut();
                *count += 1;
                if *count > 1 {
                    return Err(Error::Docker(self.error.into()));
                }
            }
            self.inner.inspect(kind, id)
        }
        fn remove(&self, kind: &str, id: &str) -> Result<()> {
            self.inner.remove(kind, id)
        }
        fn remove_image(&self, id: &str, claims: &crate::Claims) -> Result<bool> {
            self.inner.remove_image(id, claims)
        }
    }
    let root = tempfile::tempdir().unwrap();
    let mut task_labels = labels(Some(ME), "pve", "gone");
    task_labels["wrq.component"] = "ci-task".into();
    task_labels.as_object_mut().unwrap().remove("wrq.created");
    let daemon = Vanishing {
        inner: Fake::new(
            false,
            vec![
                Object {
                    kind: "container",
                    id: "vanishing",
                    labels: task_labels,
                },
                Object {
                    kind: "network",
                    id: "network",
                    labels: labels(Some(ME), "pve", "gone"),
                },
            ],
        ),
        inspections: RefCell::new(0),
        error: "No such container: vanishing",
    };
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    assert_eq!(*daemon.inspections.borrow(), 2);
    assert_eq!(daemon.inner.removed(), ["network network"]);
    let failed = Vanishing {
        inner: daemon.inner,
        inspections: RefCell::new(0),
        error: "daemon unavailable",
    };
    assert!(runner_of(&root, ME).sweep_with(&failed, &[]).is_err());
}

#[test]
fn a_runners_sweep_never_removes_another_runners_resources() {
    let root = tempfile::tempdir().unwrap();
    for generous in [false, true] {
        for (instance, theirs) in [(ME, "theirs"), (OTHER, "mine")] {
            let daemon = Fake::new(generous, two_runners());
            runner_of(&root, instance).sweep_with(&daemon, &[]).unwrap();
            let removed = daemon.removed();
            assert_eq!(removed.len(), 3, "generous={generous}: {removed:?}");
            assert!(removed.iter().all(|r| !r.ends_with(theirs)), "{removed:?}");
        }
    }
}

#[test]
fn the_sweep_still_removes_this_runners_own_orphans() {
    let root = tempfile::tempdir().unwrap();
    let mut objects = two_runners();
    let fresh = json!({"wrq.job": "fresh", "wrq.created": u64::MAX.to_string()});
    for (id, labels) in [
        ("container-active", labels(Some(ME), "pve", "active")),
        ("container-persistent", {
            let mut l = labels(Some(ME), "pve", "gone");
            l["wrq.persistent"] = "true".into();
            l
        }),
        ("container-fresh", {
            let mut l = labels(Some(ME), "pve", "fresh");
            l["wrq.created"] = fresh["wrq.created"].clone();
            l
        }),
        (
            "container-renamed-host",
            labels(Some(ME), "other-host", "gone"),
        ),
    ] {
        objects.push(Object {
            kind: "container",
            id,
            labels,
        });
    }
    objects.push(Object {
        kind: "image",
        id: "image-mine",
        labels: image_labels(Some(ME), "pve", "gone"),
    });
    objects.push(Object {
        kind: "image",
        id: "image-theirs",
        labels: image_labels(Some(OTHER), "pve", "gone"),
    });
    objects.push(Object {
        kind: "image",
        id: "image-legacy",
        labels: image_labels(None, "pve", "gone"),
    });
    std::fs::write(root.path().join("live-attempts.json"), r#"["active"]"#).unwrap();
    let daemon = Fake::new(true, objects);
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    // The images are ambiguous without an attempt that built them, so they are left in place.
    assert_eq!(
        daemon.removed(),
        [
            "container container-mine",
            "network network-mine",
            "volume volume-mine"
        ]
    );
    let log = std::fs::read_to_string(root.path().join("sweep.log")).unwrap();
    assert_eq!(
        log.trim(),
        "image image-mine for job gone: ambiguous, left in place"
    );
}

#[test]
fn legacy_objects_without_a_runner_label_are_not_swept() {
    let root = tempfile::tempdir().unwrap();
    let legacy: Vec<Object> = [
        ("container", "old-container"),
        ("network", "old-network"),
        ("volume", "old-volume"),
    ]
    .into_iter()
    .map(|(kind, id)| Object {
        kind,
        id,
        labels: labels(None, "pve", "gone"),
    })
    .collect();
    let daemon = Fake::new(true, legacy);
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.removed(), Vec::<String>::new());
}

#[test]
fn owned_needs_this_runners_id_and_host() {
    let own = labels(Some(ME), "pve", "j");
    assert!(owned(Some(&own), ME, "pve"));
    assert!(!owned(Some(&own), OTHER, "pve"));
    assert!(!owned(Some(&own), ME, "elsewhere"));
    assert!(!owned(Some(&labels(None, "pve", "j")), ME, "pve"));
    assert!(!owned(None, ME, "pve"));
}

/// Objects of a Docker host that are not this runner's, whatever their kind: a ruex-like tenant's
/// with no wrq label at all (and one that borrows only the host and job names), another runner's, and
/// a legacy wrq object made before the runner id existed.
fn not_mine(job: &str) -> Vec<Object> {
    let mut objects = Vec::new();
    for kind in ["container", "network", "volume"] {
        for (suffix, labels) in [
            ("bare", json!({})),
            (
                "ruex",
                json!({"com.docker.compose.project": "ruex", "org.example.tenant": "ruex"}),
            ),
            (
                "names-only",
                json!({"wrq.host": "pve", "wrq.job": job, "wrq.created": "1"}),
            ),
            ("other-runner", labels(Some(OTHER), "pve", job)),
            ("legacy", labels(None, "pve", job)),
        ] {
            let id: &'static str = Box::leak(format!("{kind}-{suffix}").into_boxed_str());
            objects.push(Object { kind, id, labels });
        }
    }
    for (suffix, labels) in [
        ("bare", json!({})),
        ("other-runner", image_labels(Some(OTHER), "pve", job)),
        ("legacy", image_labels(None, "pve", job)),
    ] {
        let id: &'static str = Box::leak(format!("image-{suffix}").into_boxed_str());
        objects.push(Object {
            kind: "image",
            id,
            labels,
        });
    }
    objects
}

#[test]
fn a_sweep_never_removes_an_object_without_its_own_runner_id() {
    let root = tempfile::tempdir().unwrap();
    for generous in [false, true] {
        let mut objects = not_mine("gone");
        let held = objects.len();
        objects.push(Object {
            kind: "container",
            id: "container-mine",
            labels: labels(Some(ME), "pve", "gone"),
        });
        let daemon = Fake::new(generous, objects);
        runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
        // Only the control object goes; none of the `held` others is removed, left in a log or touched.
        assert_eq!(
            daemon.removed(),
            ["container container-mine"],
            "{held} objects held"
        );
    }
    assert!(!root.path().join("sweep.log").exists());
}

#[test]
fn a_job_cleanup_removes_only_its_own_labelled_objects() {
    let root = tempfile::tempdir().unwrap();
    let mut objects = not_mine("j1");
    let mut mine = Vec::new();
    for (kind, id) in [
        ("container", "container-j1"),
        ("network", "network-j1"),
        ("volume", "volume-j1"),
    ] {
        mine.push(Object {
            kind,
            id,
            labels: labels(Some(ME), "pve", "j1"),
        });
    }
    // Mine but a persistent volume, mine but another job's, mine but on another host, and an image
    // of mine that this attempt did not build.
    let mut persistent = labels(Some(ME), "pve", "j1");
    persistent["wrq.persistent"] = "true".into();
    mine.push(Object {
        kind: "volume",
        id: "volume-persistent",
        labels: persistent,
    });
    mine.push(Object {
        kind: "container",
        id: "container-j2",
        labels: labels(Some(ME), "pve", "j2"),
    });
    mine.push(Object {
        kind: "container",
        id: "container-elsewhere",
        labels: labels(Some(ME), "elsewhere", "j1"),
    });
    mine.push(Object {
        kind: "image",
        id: "image-built",
        labels: image_labels(Some(ME), "pve", "j1"),
    });
    mine.push(Object {
        kind: "image",
        id: "image-not-built",
        labels: image_labels(Some(ME), "pve", "j1"),
    });
    objects.extend(mine);
    let runner = runner_of(&root, ME);
    for generous in [false, true] {
        let mut attempt = attempt();
        attempt.id = "j1".into();
        attempt.host = "pve".into();
        attempt.built_images = vec!["image-built".into()];
        std::fs::create_dir_all(runner.directory("j1")).unwrap();
        let daemon = Fake::new(
            generous,
            objects
                .iter()
                .map(|o| Object {
                    labels: o.labels.clone(),
                    ..*o
                })
                .collect(),
        );
        runner.cleanup_with(&daemon, &mut attempt).unwrap();
        assert_eq!(
            daemon.removed(),
            [
                "container container-j1",
                "image image-built",
                "network network-j1",
                "volume volume-j1"
            ],
            "generous={generous}"
        );
        assert!(attempt.cleaned);
    }
}

#[test]
fn cleanup_save_failure_keeps_sample_for_retry() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    attempt.id = "j1".into();
    let original = attempt.clone();
    runner.sampled.record_jobs(
        &[crate::docker::RunningJob {
            id: "container".into(),
            job: "j1".into(),
            name: "main".into(),
            service: None,
            kind: None,
        }],
        &[(
            "container".into(),
            crate::stats::Reading {
                written: Some([("8:0".into(), 123)].into()),
                ..Default::default()
            },
        )],
    );
    let daemon = Fake::new(false, Vec::new());
    let db_blocker = root.path().join("attempts.sqlite");
    std::fs::create_dir_all(&db_blocker).unwrap();
    assert!(runner.cleanup_with(&daemon, &mut attempt).is_err());
    assert_eq!(runner.sampled.written_total("j1"), Some(123));
    std::fs::remove_dir_all(&db_blocker).unwrap();
    std::fs::create_dir_all(runner.directory("j1")).unwrap();
    let mut retry = original;
    runner.cleanup_with(&daemon, &mut retry).unwrap();
    assert_eq!(runner.attempt("j1").unwrap().written_bytes, Some(123));
}

#[test]
fn quota_cleanup_rejects_unowned_scratch_path() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    attempt.scratch_dir = Some(root.path().join("foreign/project/job"));
    let daemon = Fake::new(false, Vec::new());
    let error = runner.cleanup_with(&daemon, &mut attempt).unwrap_err();
    assert!(error
        .to_string()
        .contains("invalid saved scratch directory"));
    assert!(!attempt.cleaned);
}

/// What a job's own processes made carries the job's id as `wrq.ci.run` (the CI shim labels a test's
/// containers, networks and volumes so), and the labels of the test's runner, not the job's runner. The
/// job's cleanup removes it, containers first, and leaves a persistent volume, another run's objects and
/// anything that is not `wrq.managed`, however the daemon lists.
#[test]
fn a_job_cleanup_removes_what_its_processes_made_under_its_ci_run_label() {
    let root = tempfile::tempdir().unwrap();
    let made = |run: &str| json!({"wrq.managed": "true", "wrq.ci.run": run, "wrq.runner": OTHER});
    let mut persistent = made("j1");
    persistent["wrq.persistent"] = "true".into();
    let objects = || {
        vec![
            Object {
                kind: "container",
                id: "inner-container",
                labels: made("j1"),
            },
            Object {
                kind: "network",
                id: "inner-network",
                labels: made("j1"),
            },
            Object {
                kind: "volume",
                id: "inner-volume",
                labels: made("j1"),
            },
            Object {
                kind: "volume",
                id: "inner-persistent",
                labels: persistent.clone(),
            },
            Object {
                kind: "network",
                id: "other-run-network",
                labels: made("j2"),
            },
            Object {
                kind: "network",
                id: "script-run-network",
                labels: made("wrq-ci-1-2-3"),
            },
            Object {
                kind: "network",
                id: "unmanaged-network",
                labels: json!({"wrq.ci.run": "j1"}),
            },
            Object {
                kind: "network",
                id: "ruex-network",
                labels: json!({"org.example.tenant": "ruex"}),
            },
        ]
    };
    let runner = runner_of(&root, ME);
    for generous in [false, true] {
        let mut attempt = attempt();
        attempt.id = "j1".into();
        attempt.host = "pve".into();
        std::fs::create_dir_all(runner.directory("j1")).unwrap();
        let daemon = Fake::new(generous, objects());
        runner.cleanup_with(&daemon, &mut attempt).unwrap();
        assert_eq!(
            daemon.removed(),
            [
                "container inner-container",
                "network inner-network",
                "volume inner-volume"
            ],
            "generous={generous}"
        );
        assert!(attempt.cleaned);
    }
}

/// A daemon that lists one more container than it holds: gone by the time it is inspected.
struct Vanishing(Fake);
impl Docker for Vanishing {
    fn list_images(&self) -> Result<Vec<ImageInfo>> {
        self.0.list_images()
    }
    fn dangling_images(&self) -> Result<BTreeSet<String>> {
        self.0.dangling_images()
    }
    fn images_in_use(&self) -> Result<BTreeSet<String>> {
        self.0.images_in_use()
    }
    fn untag_image(&self, reference: &str) -> Result<()> {
        self.0.untag_image(reference)
    }
    fn remove_image_by_id(&self, id: &str) -> Result<ImageRemoval> {
        self.0.remove_image_by_id(id)
    }
    fn wait_container(&self, name: &str) -> Result<crate::docker::WaitHandle> {
        self.0.wait_container(name)
    }
    fn list_runner(&self, kind: &str, runner: &str, job: Option<&str>) -> Result<Vec<String>> {
        let mut ids = self.0.list_runner(kind, runner, job)?;
        if kind == "container" {
            ids.insert(0, "container-vanished".into());
        }
        Ok(ids)
    }
    fn list_label(&self, kind: &str, key: &str, value: &str) -> Result<Vec<String>> {
        self.0.list_label(kind, key, value)
    }
    fn inspect(&self, kind: &str, id: &str) -> Result<Value> {
        self.0.inspect(kind, id)
    }
    fn remove(&self, kind: &str, id: &str) -> Result<()> {
        self.0.remove(kind, id)
    }
    fn remove_image(&self, id: &str, claims: &crate::Claims) -> Result<bool> {
        self.0.remove_image(id, claims)
    }
}

#[test]
fn an_object_that_vanishes_before_its_inspect_is_skipped_not_fatal() {
    let root = tempfile::tempdir().unwrap();
    let mut objects = vec![Object {
        kind: "container",
        id: "container-mine",
        labels: labels(Some(ME), "pve", "gone"),
    }];
    objects.extend(not_mine("gone"));
    let daemon = Vanishing(Fake::new(false, objects));
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.0.removed(), ["container container-mine"]);
}

/// An ended model check whose container's state directory was copied into the attempt.
fn copied_state(runner: &Runner, attempt: &mut crate::Attempt) -> std::path::PathBuf {
    attempt.id = "j1".into();
    attempt.host = "pve".into();
    attempt.phase = crate::Phase::Ended;
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    let state = runner.directory("j1").join("outputs/state");
    for directory in ["scratch/checkpoint", "recover", "emit"] {
        std::fs::create_dir_all(state.join(directory)).unwrap();
        std::fs::write(state.join(directory).join("big"), "engine state").unwrap();
    }
    for file in ["engine.log", "facts.json", "series.facts.jsonl"] {
        std::fs::write(state.join(file), "small").unwrap();
    }
    state
}

#[test]
fn an_ended_model_checks_cleanup_drops_its_copied_engine_state_and_keeps_its_facts() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    let state = copied_state(&runner, &mut attempt);
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut attempt)
        .unwrap();
    assert!(attempt.cleaned);
    for directory in ["scratch", "recover", "emit"] {
        assert!(!state.join(directory).exists(), "{directory}");
    }
    for file in ["engine.log", "facts.json", "series.facts.jsonl"] {
        assert!(state.join(file).is_file(), "{file}");
    }
}

#[test]
fn cleanup_leaves_a_still_running_copys_partial_state() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    let state = copied_state(&runner, &mut attempt);
    attempt.diagnostics.push(
        "state not kept: over the 600 s limit; copy process still running; partial state retained"
            .into(),
    );
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut attempt)
        .unwrap();
    assert!(state.join("scratch/checkpoint/big").exists());
}

#[test]
fn maintenance_drops_the_engine_state_of_an_attempt_cleaned_before_it_existed() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    let state = copied_state(&runner, &mut attempt);
    attempt.cleaned = true;
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut attempt)
        .unwrap();
    assert!(!state.join("scratch").exists());
    assert!(state.join("facts.json").is_file());
}

#[test]
fn cleanup_keeps_a_container_jobs_declared_outputs_and_a_running_attempts_state() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut container = attempt();
    let state = copied_state(&runner, &mut container);
    container.expectation = None;
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut container)
        .unwrap();
    assert!(state.join("scratch").is_dir(), "a container job's output");
    let mut running = attempt();
    copied_state(&runner, &mut running);
    running.phase = crate::Phase::Running;
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut running)
        .unwrap();
    assert!(state.join("scratch").is_dir(), "an attempt still running");
}

fn container(id: &'static str, labels: Value) -> Object {
    Object {
        kind: "container",
        id,
        labels,
    }
}

/// Six accepted starts numbered 1 to 6 in the order of `JOBS`, one old container each, and the
/// owner's `wrq-runner` container, which carries only `wrq.acceptance=33`.
const JOBS: [&str; 6] = ["older", "known", "kept", "stateful", "young", "newer"];

fn accepted_fixture(root: &tempfile::TempDir) -> Vec<Object> {
    for job in JOBS {
        crate::number_start(root.path(), job).unwrap();
    }
    std::fs::write(
        root.path().join("accepted-attempts.json"),
        serde_json::to_vec(&JOBS).unwrap(),
    )
    .unwrap();
    std::fs::write(root.path().join("live-attempts.json"), r#"["known"]"#).unwrap();
    std::fs::write(
        root.path().join("checkpoint-references.json"),
        r#"["kept"]"#,
    )
    .unwrap();
    let mut stateful = attempt();
    stateful.id = "stateful".into();
    crate::attempt_db::save_attempt_to_db(root.path(), &stateful).unwrap();
    let mut objects: Vec<Object> = JOBS
        .iter()
        .map(|job| {
            let id: &'static str = Box::leak(format!("container-{job}").into_boxed_str());
            let mut labels = labels(Some(ME), "pve", job);
            if *job == "young" {
                labels["wrq.created"] = u64::MAX.to_string().into();
            }
            container(id, labels)
        })
        .collect();
    objects.push(container(
        "wrq-runner",
        json!({"wrq.acceptance": "33", "wrq.managed": "true"}),
    ));
    objects
}

#[test]
fn an_unlisted_covered_attempt_without_state_is_swept_after_the_grace() {
    let root = tempfile::tempdir().unwrap();
    let objects = accepted_fixture(&root);
    // Covers numbers 1 to 5: everything but "newer".
    crate::save_coverage(
        root.path(),
        Some(&crate::Coverage {
            instance: ME.into(),
            number: 5,
        }),
    )
    .unwrap();
    let daemon = Fake::new(true, objects);
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    // "newer" is above the coverage; "known" is live, "kept" a checkpoint reference, "stateful" has
    // state, "young" is inside the grace; the owner's container is never touched.
    assert_eq!(daemon.removed(), ["container container-older"]);
}

#[test]
fn without_a_trusted_coverage_every_accepted_attempt_stays_protected() {
    for coverage in [
        None,
        Some(crate::Coverage {
            instance: OTHER.into(),
            number: 100,
        }),
    ] {
        let root = tempfile::tempdir().unwrap();
        let objects = accepted_fixture(&root);
        crate::save_coverage(root.path(), coverage.as_ref()).unwrap();
        let daemon = Fake::new(true, objects);
        runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
        assert!(daemon.removed().is_empty(), "{coverage:?}");
    }
}

#[test]
fn maintenance_does_not_evict_an_attempt_with_a_stuck_copy() {
    let _docker = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner = Runner {
        config: RunnerConfig {
            host: "pve".into(),
            retention_age: std::time::Duration::ZERO,
            disk_floor: 0,
            ..RunnerConfig::default()
        },
        ..runner_of(&root, ME)
    };
    let mut ended = attempt();
    ended.id = "old".into();
    ended.host = "pve".into();
    ended.phase = crate::Phase::Ended;
    ended.cleaned = true;
    ended.ended_ms = Some(1);
    ended
        .diagnostics
        .push(crate::lifecycle::COPY_STILL_RUNNING.into());
    std::fs::create_dir(root.path().join("old")).unwrap();
    runner.save(&ended).unwrap();
    assert!(runner.prune_attempt("old", 2, || true).unwrap().is_none());
    assert!(runner.has_attempt("old").unwrap());
}

#[test]
fn a_maintenance_pass_keeps_no_attempts_output_and_expiry_keeps_its_facts() {
    let _docker = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner = Runner {
        config: RunnerConfig {
            host: "pve".into(),
            retention_age: std::time::Duration::from_millis(1),
            disk_floor: 0,
            ..RunnerConfig::default()
        },
        ..runner_of(&root, ME)
    };
    let mut ended = attempt();
    ended.id = "old".into();
    ended.host = "pve".into();
    ended.phase = crate::Phase::Ended;
    ended.cleaned = true;
    ended.ended_ms = Some(1);
    ended.steps = vec![crate::Step {
        timestamp_ms: 1,
        depth: 0,
        name: "build".into(),
        status: "started".into(),
    }];
    ended.log = (1..=3)
        .map(|sequence| crate::LogLine {
            sequence,
            newline: true,
            timestamp_ms: sequence,
            service: "job".into(),
            stream: crate::Stream::Stdout,
            text: "output".into(),
        })
        .collect();
    std::fs::create_dir(root.path().join("old")).unwrap();
    runner.save(&ended).unwrap();
    let slim = ended.clone().without_output();
    assert!(slim.log.is_empty() && slim.steps.is_empty() && slim.seen.is_empty());
    assert_eq!(
        (slim.phase, slim.ended_ms, slim.cleaned),
        (ended.phase, ended.ended_ms, true)
    );
    runner.maintain().unwrap();
    assert!(
        runner.has_attempt("old").unwrap(),
        "runner-local Ended is not coordinator confirmation"
    );
    assert!(runner.prune_attempt("old", 1, || true).unwrap().is_none());
    assert!(runner.prune_attempt("old", 2, || false).unwrap().is_none());
    let checked = std::cell::Cell::new(false);
    assert!(runner
        .prune_attempt("old", 2, || !checked.replace(true))
        .unwrap()
        .is_none());
    assert!(runner.has_attempt("old").unwrap());
    assert!(
        !runner.expired_path("old").exists(),
        "a veto must leave no expiration marker"
    );
    assert!(runner.prune_attempt("old", 2, || true).unwrap().is_some());
    let expired = runner.recover_attempt("old").unwrap();
    assert_eq!(expired.steps.len(), 1, "the facts it keeps");
    assert!(expired.log.is_empty(), "the log it drops");
    assert!(!root.path().join("old").exists());
}

#[test]
fn quarantine_unreadable_handles_db_only_corrupt_row_without_directory() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(root.path().to_path_buf(), RunnerConfig::default()).unwrap();
    let _ = crate::SqliteAttemptDb::open(root.path()).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, log_count, record)
         VALUES ('db-only', 'Running', 0, 0, 0, 0, 0, 'not-json')",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(!runner.directory("db-only").exists());
    runner.maintain_with(|| {}).unwrap();
    assert!(!runner.has_attempt("db-only").unwrap());
    assert!(runner
        .directory("db-only.unreadable")
        .join("unreadable-error.json")
        .is_file());
}
