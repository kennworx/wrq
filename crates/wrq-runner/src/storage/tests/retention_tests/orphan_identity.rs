// r[verify jobs.orphan-identity]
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
            "wrq.host=host1",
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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('old', 'invalid', 1, 0, 0, 1)",
        [],
    )
    .unwrap();
    let entries = runner
        .list_attempts_from(vec!["old".into()], None, |_| {}, |_, _, _| {})
        .unwrap();
    assert!(
        matches!(&entries[..], [crate::retention::ListedAttempt::Unreadable { error, .. }] if error.contains("invalid attempt phase"))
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

// r[verify jobs.orphan-identity]
#[test]
fn orphan_sweep_spares_a_volume_whose_owner_changed_after_inventory() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let old = labels(Some(ME), "host1", "old");
    let new = labels(Some(ME), "host1", "new");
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
            labels: labels(Some(ME), "host1", &live.id),
        }],
    );
    runner.sweep_with(&daemon, &[]).unwrap();
    assert_eq!(daemon.removed(), Vec::<String>::new());
    assert!(logs.is_dir());
    assert!(unrelated.is_dir());
    assert!(!orphan.exists());
}

// r[verify jobs.unreadable-attempt]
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
            labels: labels(Some(ME), "host1", "old"),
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
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms) VALUES ('old', 'invalid', 1, 0, 0, 1)",
        [],
    )
    .unwrap();
    let error = runner.sweep_with(&daemon, &[]).unwrap_err();
    assert!(error.to_string().contains("invalid attempt phase"));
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
    ended.next_log_sequence = 1;
    ended.log.push(crate::LogLine {
        sequence: 1,
        timestamp_ms: 1,
        service: "job".into(),
        stream: crate::Stream::Stdout,
        newline: true,
        text: "retained through image cleanup".into(),
    });
    std::fs::create_dir(runner.directory(&ended.id)).unwrap();
    runner.save(&ended).unwrap();
    let mut daemon = Fake::new(
        false,
        ["removed", "ambiguous", "in-use"]
            .into_iter()
            .map(|id| Object {
                kind: "image",
                id,
                labels: image_labels(Some(ME), "host1", &ended.id),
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
    assert_eq!(runner.log_page(&ended.id, 0).unwrap().lines, ended.log);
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

// r[verify jobs.scratch-cleanup]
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
            labels: labels(Some(ME), "host1", "orphan"),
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

// r[verify jobs.scratch-cleanup]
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
    let mut task_labels = labels(Some(ME), "host1", "gone");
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
                    labels: labels(Some(ME), "host1", "gone"),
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
