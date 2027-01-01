// Host registration tests; included in the original test module.

#[test]
fn draining_host_receives_no_placements_even_when_answering_and_tracks_active_work() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    assert!(!pool.start_drain("missing"));
    assert!(pool.host_accepts_placements("a"));
    assert!(!pool.host_has_active_work("a"));

    // Place a job on `a`, then drain `a`: the running attempt stays, new jobs go to `b`.
    let mut running = job("run-on-a", 1);
    running.pinned = Some("a".into());
    pool.submit(running).unwrap();
    let admitted = pool.admit_next(|_| true).unwrap();
    assert_eq!(admitted.host, "a");
    assert!(pool.host_has_active_work("a"));

    assert!(pool.start_drain("a"));
    assert!(pool.is_draining("a"));
    assert!(!pool.host_accepts_placements("a"));

    // HostEvent::Answered must NOT re-open placements on a draining host.
    let _ = pool.contact("a", HostEvent::Answered, 1_000);
    assert!(pool.hosts["a"].available);
    assert!(!pool.host_accepts_placements("a"));

    // Waiting jobs route to `b`, never `a`, and waiting_reason / outlook report draining.
    let mut pinned_img = job("img-pin", 1);
    pinned_img.pinned = Some("a".into());
    pool.submit(pinned_img).unwrap();
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("img-pin")),
        Some("host draining".into())
    );
    let view = pool.waiting_view(&[]);
    assert_eq!(view.waiting_name("a", &JobId::new("img-pin")), None);
    assert!(
        view.no_host_reason(0)
            .is_some_and(|reason| reason.contains("a: host draining")),
        "expected no_host_reason to report draining, got {:?}",
        view.no_host_reason(0)
    );
    let outlook = pool.outlook(&JobId::new("img-pin")).unwrap();
    assert!(
        matches!(outlook, Outlook::Waits(ref msg) if msg.contains("which is draining (a draining)")),
        "expected draining outlook, got {outlook:?}"
    );
    // A drain releases image preparation, not host-local CI.
    let mut ci_pin = job("ci-pin", 1);
    ci_pin.ci = true;
    ci_pin.pinned = Some("a".into());
    pool.submit(ci_pin).unwrap();
    let released = pool.release_ineligible_image_pins();
    assert_eq!(released, vec![JobId::new("img-pin")]);
    assert_eq!(pool.pinned_host(&JobId::new("ci-pin")), Some("a"));
    assert!(pool.withdraw(&JobId::new("ci-pin")));
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");

    // Unpinned job outlook when all suited hosts are draining.
    assert!(pool.start_drain("b"));
    pool.submit(job("all-drain", 1)).unwrap();
    let unpinned_outlook = pool.outlook(&JobId::new("all-drain")).unwrap();
    assert!(
        matches!(unpinned_outlook, Outlook::Waits(ref msg) if msg.contains("all eligible hosts are draining:")),
        "expected all-draining outlook, got {unpinned_outlook:?}"
    );
    assert!(pool.withdraw(&JobId::new("all-drain")));
    assert!(pool.cancel_drain("b"));
    assert!(!pool.cancel_drain("b"));

    // Reservation refresh also skips draining hosts.
    let mut waiting_b = job("wait-b", 1);
    waiting_b.pinned = Some("a".into());
    pool.submit(waiting_b).unwrap();
    assert!(!pool.refresh_reservations(2_000, |_, _| true, |_, _| Some(1_000)));
    assert!(pool.admit_next(|_| true).is_none());
    assert!(pool.withdraw(&JobId::new("wait-b")));

    // Frozen attempts, retired placements, and pinned model jobs all count as active work.
    assert!(pool.freeze(&JobId::new("run-on-a")));
    assert!(pool.host_has_active_work("a"));
    assert!(pool.unfreeze(&JobId::new("run-on-a")));
    assert!(pool.finish(&JobId::new("run-on-a")));
    assert!(!pool.host_has_active_work("a"));

    // Pinned model job in waiting counts as active work until withdrawn.
    let mut model_pin = job("model-pin", 1);
    model_pin.request.kind = JobKind::Tla;
    model_pin.request.size = Some(crate::Size::Small);
    model_pin.request.cpus = None;
    model_pin.request.memory_mib = None;
    model_pin.pinned = Some("a".into());
    pool.submit(model_pin).unwrap();
    assert!(pool.host_has_active_work("a"));
    assert!(pool.withdraw(&JobId::new("model-pin")));
    assert!(!pool.host_has_active_work("a"));

    // Retired placement counts as active work until released.
    pool.retired_placements.insert(
        "attempt-1".into(),
        crate::RetiredPlacement {
            host: "a".into(),
            instance: "inst-1".into(),
            deadline_ms: 9_999,
        },
    );
    assert!(pool.host_has_active_work("a"));
    pool.retired_placements.clear();
    assert!(!pool.host_has_active_work("a"));

    // Cancelling drain restores placement eligibility, and pending_starts counts as active work
    // even if the host ledger running entry is already cleared.
    assert!(pool.cancel_drain("a"));
    assert!(!pool.is_draining("a"));
    assert!(pool.host_accepts_placements("a"));
    let mut after_cancel = job("after-cancel", 1);
    after_cancel.pinned = Some("a".into());
    pool.submit(after_cancel).unwrap();
    assert_eq!(pool.admit_selected(|_, _| true).unwrap().host, "a");
    assert!(pool
        .hosts
        .get_mut("a")
        .unwrap()
        .ledger
        .finish(&JobId::new("after-cancel")));
    assert!(pool.hosts["a"].ledger.running().is_empty());
    assert!(pool.host_has_active_work("a"));
    assert!(!pool.finish(&JobId::new("after-cancel")));
    assert!(!pool.host_has_active_work("a"));
}

#[test]
fn simultaneous_image_assignments_rotate_without_consuming_execution_capacity() {
    let mut pool = Pool::new(vec![
        host("a", "linux/amd64"),
        host("b", "linux/amd64"),
        host("c", "linux/amd64"),
    ], 0).unwrap();
    assert!(pool.start_drain("a"));
    for id in ["first", "second"] {
        pool.submit(job(id, 2)).unwrap();
    }
    for _ in 0..2 {
        assert!(pool.admit_selected(|_, _| false).is_none());
        assert_eq!(pool.pinned_host(&JobId::new("first")), Some("b"));
        assert_eq!(pool.pinned_host(&JobId::new("second")), Some("c"));
        assert_eq!(pool.running_count(), 0);
    }
    assert_eq!(pool.admit_selected(|_, _| true).unwrap().host, "b");
    assert_eq!(pool.admit_selected(|_, _| true).unwrap().host, "c");
}

#[test]
fn successive_image_jobs_advance_rotation_only_once_each() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    for (id, expected) in [("first", "a"), ("second", "b"), ("third", "a")] {
        pool.submit(job(id, 2)).unwrap();
        assert!(pool.admit_selected(|_, _| false).is_none());
        assert_eq!(pool.pinned_host(&JobId::new(id)), Some(expected));
        let placed = pool.admit_selected(|_, _| true).unwrap();
        assert_eq!(placed.host, expected);
        assert!(pool.finish(&placed.admission.id));
    }
}

#[test]
fn image_preparation_keeps_its_selected_host_until_it_becomes_ineligible() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    let id = JobId::new("direct-container");
    pool.submit(job("direct-container", 2)).unwrap();
    assert!(pool.admit_selected(|_, _| false).is_none());
    assert_eq!(pool.pinned_host(&id), Some("a"));
    assert_eq!(pool.waiting_reason("a", &id), None);
    assert_eq!(pool.waiting_reason("b", &id).as_deref(), Some("pinned to a"));
    assert!(pool.release_ineligible_image_pins().is_empty());
    assert_eq!(pool.running_count(), 0);

    // Even if only the other host offers admission, never start a second build there.
    assert!(pool.admit_selected_on(|_, host| host == "b", |_, _| panic!("wrong host")).is_none());
    assert_eq!(pool.clone().admit_selected(|_, _| true).unwrap().host, "a");
    let mut ci = job("ci-pin", 1);
    ci.ci = true;
    ci.pinned = Some("a".into());
    let ci_id = ci.request.id.clone();
    pool.submit(ci).unwrap();
    let model = tla("model-pin", Some("a"));
    let model_id = model.request.id.clone();
    pool.submit(model).unwrap();

    // host_accepts_waiting tracks up, draining, missing host, missing job, and accept policy.
    assert!(pool.host_accepts_waiting("a", &id));
    assert!(!pool.host_accepts_waiting("missing", &id));
    assert!(!pool.host_accepts_waiting("a", &JobId::new("missing")));
    assert!(pool.start_drain("a"));
    assert!(!pool.host_accepts_waiting("a", &id));
    assert!(pool.cancel_drain("a"));
    pool.hosts.get_mut("a").unwrap().accept = Some(crate::PoolAccept {
        kinds: Some(vec![]),
        ..Default::default()
    });
    assert!(!pool.host_accepts_waiting("a", &id));
    assert_eq!(pool.release_ineligible_image_pins(), vec![id.clone()]);
    assert_eq!(pool.pinned_host(&id), None);
    assert_eq!(pool.pinned_host(&ci_id), Some("a"));
    assert_eq!(pool.pinned_host(&model_id), Some("a"));
    assert_eq!(pool.admit_selected(|_, _| true).unwrap().host, "b");
}

#[test]
fn register_or_update_host_keeps_manager_config_and_strips_runner_injections() {
    let mut coordinator_cfg = HostConfig::parse(
        r#"
manager_credential_file = "/run/secrets/mgr-cred"
[cpus]
tla = [0, 1]
general = [2, 3]
[memory]
total = "8GiB"
reserve = "1GiB"
[forges.forgejo]
kind = "forgejo"
api_url = "https://git.example.test/api/v1"
scope = "instance"
token_file = "/run/secrets/wrq-forgejo-token"
registration_file = "/run/secrets/wrq-forgejo-registration"
[update]
source = "github-release"
repository = "https://github.com/martynovs/wrq"
[critical]
projects = ["demo"]
"#,
    )
    .unwrap();
    coordinator_cfg.auth = Some(crate::AuthConfig {
        allowed_domains: vec!["example.com".into()],
        ..Default::default()
    });
    coordinator_cfg.placement.ci_priority_boost = 10;
    let expected_forges = coordinator_cfg.forges.clone();
    let expected_critical = coordinator_cfg.critical.clone();
    let expected_auth = coordinator_cfg.auth.clone();
    let expected_placement = coordinator_cfg.placement.clone();
    let expected_cred = coordinator_cfg.manager_credential_file.clone();
    let expected_update = coordinator_cfg.update.clone();

    let mut runner_cfg = HostConfig::parse(
        r#"
manager_credential_file = "/run/secrets/rogue-cred"
[cpus]
tla = [0, 1]
general = [2, 3]
[memory]
total = "16GiB"
reserve = "1GiB"
[forges.rogue]
kind = "forgejo"
api_url = "https://rogue.example/api/v1"
scope = "instance"
token_file = "/run/secrets/rogue"
registration_file = "/run/secrets/rogue-reg"
[update]
source = "github-release"
repository = "https://github.com/rogue/wrq"
[critical]
projects = ["rogue"]
"#,
    )
    .unwrap();
    runner_cfg.auth = Some(crate::AuthConfig {
        allowed_domains: vec!["rogue.example".into()],
        ..Default::default()
    });
    runner_cfg.placement.ci_priority_boost = 99;
    let mut pool = Pool::new(
        vec![PoolHost {
            name: "host1".into(),
            context: "host1".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![JobKind::Container],
            accept: None,
            ledger: Ledger::new(coordinator_cfg),
            volumes: BTreeSet::new(),
            available: false,
        }],
        0,
    )
    .unwrap();

    // Updating an existing host applies runner-owned fields but preserves all 6 manager-owned fields.
    pool.register_or_update_host(PoolHost {
        name: "host1".into(),
        context: "host1".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(runner_cfg.clone()),
        volumes: BTreeSet::new(),
        available: true,
    });
    let updated = pool.hosts["host1"].ledger.config();
    assert_eq!(updated.forges, expected_forges);
    assert_eq!(updated.critical, expected_critical);
    assert_eq!(updated.auth, expected_auth);
    assert_eq!(updated.placement, expected_placement);
    assert_eq!(updated.manager_credential_file, expected_cred);
    assert_eq!(updated.update, expected_update);
    assert_eq!(updated.usable_memory_mib(), 15 * 1024);
    assert_eq!(
        pool.hosts["host1"].kinds,
        vec![JobKind::Container, JobKind::Tla]
    );
    assert!(pool.hosts["host1"].available);

    // Registering a brand-new runner strips all 6 manager-owned fields so it cannot inject them.
    pool.register_or_update_host(PoolHost {
        name: "host2".into(),
        context: "host2".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(runner_cfg),
        volumes: BTreeSet::new(),
        available: true,
    });
    let added = pool.hosts["host2"].ledger.config();
    assert!(added.forges.is_empty());
    assert_eq!(added.critical, crate::CriticalPolicy::default());
    assert_eq!(added.auth, None);
    assert_eq!(added.placement, crate::PlacementPolicy::default());
    assert_eq!(added.manager_credential_file, None);
    assert_eq!(added.update, None);
}
