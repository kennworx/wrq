use super::*;
use crate::{lifecycle::decide, retention_tests::attempt, Outcome};

fn fixture() -> tempfile::TempDir {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn container(id: &str) -> Container {
    serde_json::from_value(serde_json::json!({
        "Id": id,
        "State": {"Running":false,"Status":"exited","FinishedAt":"", "OOMKilled":false,"ExitCode":137,"Error":""},
        "Config": {"Labels":{"com.docker.compose.service":"job"},"WorkingDir":"/work"}
    })).unwrap()
}

#[test]
fn only_positive_oom_kill_is_evidence() {
    for text in [
        "",
        "oom 1\n",
        "oom_kill 0\n",
        "oom_kill -1",
        "oom_kill nope",
        "oom_kill 1 extra",
        "oom_kill 18446744073709551616",
    ] {
        assert!(!killed(text), "{text}");
    }
    assert!(killed("low 0\noom 2\noom_kill 1\noom_group_kill 0\n"));
    assert!(killed("oom_kill 2\n"));
}

#[test]
fn locate_exact_container_groups_including_rootless_paths() {
    let f = fixture();
    let ids = BTreeSet::from(["a".repeat(64), "b".repeat(64), "c".repeat(64)]);
    for (id, path) in ids.iter().zip([
        format!("system.slice/docker-{}.scope", "a".repeat(64)),
        format!(
            "user.slice/user-1000.slice/user@1000.service/libpod-{}.scope",
            "b".repeat(64)
        ),
        format!("docker/{}", "c".repeat(64)),
    ]) {
        let group = f.path().join(&path);
        fs::create_dir_all(&group).unwrap();
        fs::write(group.join("memory.events"), "oom_kill 0\n").unwrap();
        assert_eq!(locate(f.path(), &ids).get(id), Some(&group));
    }
    fs::create_dir(f.path().join(format!("not-{}", "a".repeat(64)))).unwrap();
    assert_eq!(locate(f.path(), &ids).len(), 3);
    assert!(locate(&f.path().join("missing"), &ids).is_empty());
    assert!(locate(f.path(), &BTreeSet::new()).is_empty());
}

#[test]
fn observer_retains_evidence_before_cgroup_removal_and_recovery() {
    let f = fixture();
    let directory = f.path().join("attempt");
    fs::create_dir(&directory).unwrap();
    let id = "a".repeat(64);
    let group = f.path().join("cgroups").join(format!("docker-{id}.scope"));
    fs::create_dir_all(&group).unwrap();
    fs::write(group.join("memory.events"), "oom_kill 0\n").unwrap();
    let mut containers = [container(&id)];
    let observer = Observer::new(Some(f.path().join("cgroups")));
    observer.observe(&directory, &mut containers);
    assert!(!containers[0].kernel_oom);
    assert_eq!(
        decide(&attempt(), &containers, false),
        Some(Outcome::Failed(137))
    );
    fs::write(group.join("memory.events"), "oom_kill 1\n").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !retained(&directory, &id) {
        assert!(
            std::time::Instant::now() < deadline,
            "observer missed evidence"
        );
        thread::yield_now();
    }
    fs::remove_dir_all(group).unwrap();
    drop(observer);
    let recovered = Observer::new(Some(f.path().join("cgroups")));
    recovered.observe(&directory, &mut containers);
    assert!(!containers[0].state.oom);
    assert!(containers[0].kernel_oom);
    assert_eq!(decide(&attempt(), &containers, false), Some(Outcome::Oom));
    assert!(recovered.state.lock().unwrap().watches.is_empty());
}

#[test]
fn unavailable_or_malformed_observation_and_failed_persistence_are_ignored() {
    let f = fixture();
    let directory = f.path().join("attempt");
    fs::create_dir(&directory).unwrap();
    let id = "a".repeat(64);
    let other = "b".repeat(64);
    let mut containers = [container(&id), container(&other), container("invalid")];
    let disabled = Observer::new(None);
    persist(&directory, &id, "oom_kill 1\n").unwrap();
    disabled.observe(&directory, &mut containers);
    assert!(!containers[0].kernel_oom);
    disabled.state.lock().unwrap().sample(true);
    fs::remove_dir_all(directory.join("oom")).unwrap();

    let root = f.path().join("cgroups");
    let group = root.join(format!("libpod-{id}.scope"));
    fs::create_dir_all(&group).unwrap();
    let observer = Observer::new(Some(root));
    observer.observe(&directory, &mut containers); // missing events file
    fs::write(group.join("memory.events"), "oom_kill bad\n").unwrap();
    observer.observe(&directory, &mut containers);
    assert!(containers.iter().all(|c| !c.kernel_oom));
    fs::write(directory.join("oom"), "blocks evidence directory").unwrap();
    fs::write(group.join("memory.events"), "oom_kill 1\n").unwrap();
    observer.observe(&directory, &mut containers);
    assert!(!containers[0].kernel_oom);
    fs::remove_file(directory.join("oom")).unwrap();
    observer.observe(&directory, &mut containers);
    assert!(containers[0].kernel_oom);
    assert!(!containers[1].kernel_oom);
    observer.forget(&directory);
    assert!(observer.state.lock().unwrap().watches.is_empty());
}

#[test]
fn failed_file_sync_after_positive_write_is_not_retained() {
    let f = fixture();
    let id = "a".repeat(64);
    let text = "low 0\noom_kill 1\noom_group_kill 0\n";
    let result = persist_with_sync(f.path(), &id, text, |file| {
        if file.metadata()?.is_file() {
            // Inject the error only after the complete positive snapshot has been written.
            assert_eq!(file.metadata()?.len(), u64::try_from(text.len()).unwrap());
            return Err(io::Error::from_raw_os_error(5));
        }
        file.sync_all()
    });
    assert!(result.is_err());
    assert!(
        !retained(f.path(), &id),
        "failed sync exposed positive evidence"
    );
}

#[test]
fn failed_publication_stays_unobserved_until_a_successful_retry() {
    for failure in 0..3 {
        let f = fixture();
        let id = "a".repeat(64);
        let step = std::cell::Cell::new(0);
        let result = persist_with_sync(f.path(), &id, "oom_kill 1\n", |file| {
            let current = step.replace(step.get() + 1);
            if current == failure {
                return Err(io::Error::from_raw_os_error(5));
            }
            file.sync_all()
        });
        assert!(result.is_err());
        assert!(!f.path().join("oom").join(&id).exists());
        assert_eq!(fs::read_dir(f.path().join("oom")).unwrap().count(), 0);
        let root = f.path().join("cgroups");
        let mut containers = [container(&id)];
        let observer = Observer::new(Some(root.clone()));
        observer.observe(f.path(), &mut containers);
        observer.state.lock().unwrap().sample(true);
        assert!(!containers[0].kernel_oom);
        assert!(observer.state.lock().unwrap().watches.contains_key(&id));
        drop(observer);
        let recovered = Observer::new(Some(root.clone()));
        recovered.observe(f.path(), &mut containers);
        assert!(!containers[0].kernel_oom);
        let group = root.join(format!("docker-{id}.scope"));
        fs::create_dir_all(&group).unwrap();
        fs::write(group.join("memory.events"), "oom_kill 1\n").unwrap();
        recovered.observe(f.path(), &mut containers);
        assert!(containers[0].kernel_oom);
        assert!(recovered.state.lock().unwrap().watches.is_empty());
    }
}

#[test]
fn interrupted_staging_prefix_is_ignored_by_observation_and_recovery() {
    let f = fixture();
    let evidence = f.path().join("oom");
    fs::create_dir(&evidence).unwrap();
    let id = "a".repeat(64);
    let mut staging = tempfile::NamedTempFile::new_in(evidence).unwrap();
    staging.write_all(b"oom_kill 1\n").unwrap();
    staging.as_file().sync_all().unwrap();
    let _unfinished = staging.into_temp_path().keep().unwrap();
    assert!(!retained(f.path(), &id));
    for _ in 0..2 {
        let observer = Observer::new(Some(f.path().join("missing-cgroups")));
        let mut containers = [container(&id)];
        observer.observe(f.path(), &mut containers);
        observer.state.lock().unwrap().sample(true);
        assert!(!containers[0].kernel_oom);
        assert!(observer.state.lock().unwrap().watches.contains_key(&id));
    }
}

#[test]
fn failed_rename_does_not_publish_staged_evidence() {
    let f = fixture();
    let id = "a".repeat(64);
    fs::create_dir_all(f.path().join("oom").join(&id)).unwrap();
    assert!(persist(f.path(), &id, "oom_kill 1\n").is_err());
    assert!(!retained(f.path(), &id));
    assert_eq!(fs::read_dir(f.path().join("oom")).unwrap().count(), 1);
}

#[test]
fn a_docker_oom_between_tree_searches_survives_cgroup_removal() {
    let f = fixture();
    let root = f.path().join("cgroups");
    let directory = f.path().join("attempt");
    fs::create_dir(&directory).unwrap();
    let id = "a".repeat(64);
    fs::create_dir(&root).unwrap();
    let stat = root.join("cgroup.stat");
    for (group, custom_parent) in [
        (root.join(format!("system.slice/docker-{id}.scope")), false),
        (root.join("docker").join(&id), false),
        (
            root.join(format!("jobs.slice/jobs-ci.slice/docker-{id}.scope")),
            true,
        ),
        (root.join("docker/relative").join(&id), true),
    ] {
        fs::write(&stat, "nr_descendants 10\n").unwrap();
        let observer = Observer::new(Some(root.clone()));
        let mut containers = [container(&id)];
        observer.observe(&directory, &mut containers);
        {
            // Run one background sample between create and cleanup, before
            // another walk of the cgroup tree is due.
            let mut state = observer.state.lock().unwrap();
            fs::create_dir_all(&group).unwrap();
            fs::write(group.join("memory.events"), "oom_kill 1\n").unwrap();
            if custom_parent {
                fs::write(&stat, "nr_descendants 11\n").unwrap();
            }
            state.located_at = Some(Instant::now());
            state.sample(false);
            fs::remove_dir_all(&group).unwrap();
        }
        observer.observe(&directory, &mut containers);
        assert_eq!(decide(&attempt(), &containers, false), Some(Outcome::Oom));
        fs::remove_dir_all(directory.join("oom")).unwrap();
    }
}

/// Walking the whole tree every 2 ms consumed CPU even on nearly idle hosts.
/// No new observation or change in the tree means no early search.
#[test]
fn a_group_not_found_is_searched_for_again_only_after_a_pause() {
    let f = fixture();
    let id = "a".repeat(64);
    let mut state = State {
        root: Some(f.path().join("cgroups")),
        watches: BTreeMap::from([(
            id.clone(),
            Watch::new(&f.path().join("attempt"), &f.path().join("cgroups"), &id),
        )]),
        stopped: false,
        located_at: None,
        descendants: None,
    };
    fs::create_dir_all(f.path().join("cgroups")).unwrap();
    state.sample(false);
    assert!(state.watches[&id].events.is_none());
    // The group appears at once after the search: a pass within the pause leaves it unseen …
    fs::create_dir_all(f.path().join("cgroups").join(format!("docker-{id}.scope"))).unwrap();
    state.sample(false);
    assert!(
        state.watches[&id].events.is_none(),
        "searched again within the pause"
    );
    // … a container just observed is searched for at once, and so is any pass after the pause.
    state.sample(true);
    assert!(state.watches[&id].events.is_some());
    state.watches.get_mut(&id).unwrap().events = None;
    state.located_at = std::time::Instant::now().checked_sub(LOCATE_EVERY);
    state.sample(false);
    assert!(state.watches[&id].events.is_some());
}

#[test]
fn the_observer_thread_sleeps_until_woken_while_it_watches_nothing() {
    let f = fixture();
    let observer = Observer::new(Some(f.path().join("cgroups")));
    // Parked without a timeout, it wakes about never; on a 2 ms timeout it woke 250 times here.
    let wakes = || -> u64 {
        fs::read_dir("/proc/self/task")
            .unwrap()
            .flatten()
            .filter(|task| {
                fs::read_to_string(task.path().join("comm"))
                    .is_ok_and(|name| name.trim() == "wrq-oom")
            })
            .filter_map(|task| fs::read_to_string(task.path().join("status")).ok())
            .flat_map(|status| {
                status
                    .lines()
                    .filter_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
                    .filter_map(|count| count.trim().parse::<u64>().ok())
                    .collect::<Vec<_>>()
            })
            .sum()
    };
    crate::clock::sleep_blocking(Duration::from_millis(100));
    let before = wakes();
    crate::clock::sleep_blocking(Duration::from_millis(500));
    assert!(
        wakes() - before <= 5,
        "the idle observer woke {} times",
        wakes() - before
    );
    drop(observer);
}
