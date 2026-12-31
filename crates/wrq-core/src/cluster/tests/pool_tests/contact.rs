// Contact tests; included in the original test module.

fn pool_of(names: &[&str]) -> Pool {
    Pool::new(
        names.iter().map(|name| host(name, "linux/amd64")).collect(),
        0,
    )
    .unwrap()
}

fn tla(id: &str, pinned: Option<&str>) -> PoolJob {
    let mut job = job(id, 1);
    job.request.kind = JobKind::Tla;
    job.request.size = Some(crate::Size::Small);
    job.pinned = pinned.map(Into::into);
    job
}

/// The default times: silent at 30 s, down 120 s later.
const SILENT_AT: u64 = 30_000;
const DOWN_AT: u64 = 150_000;

#[test]
fn a_host_not_yet_observed_counts_as_up_and_an_unknown_one_has_no_state() {
    let mut pool = pool_of(&["a"]);
    assert_eq!(pool.host_state("a"), Some(HostState::Up));
    assert_eq!(pool.host_state("absent"), None);
    assert!(pool.contact("absent", HostEvent::Tick, 1).is_empty());
}

#[test]
fn the_clock_of_a_host_starts_at_its_first_observation() {
    let mut pool = pool_of(&["a"]);
    assert!(pool.tick(1_000_000).is_empty());
    assert!(pool.tick(1_000_000 + SILENT_AT - 1).is_empty());
    assert_eq!(
        pool.tick(1_000_000 + SILENT_AT),
        [(
            "a".to_owned(),
            HostChange::WentSilent {
                since_ms: 1_000_000 + SILENT_AT
            }
        )]
    );
}

#[test]
fn a_silent_host_gets_no_job_and_an_answer_gives_it_back() {
    let mut pool = pool_of(&["a", "b"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, SILENT_AT);
    let changes = pool.tick(SILENT_AT);
    assert_eq!(
        changes,
        [(
            "a".to_owned(),
            HostChange::WentSilent {
                since_ms: SILENT_AT
            }
        )]
    );
    assert!(!pool.hosts["a"].available && pool.hosts["b"].available);
    pool.submit(job("one", 1)).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    let returned = pool.contact("a", HostEvent::Answered, SILENT_AT + 1);
    assert_eq!(
        returned,
        [HostChange::Returned {
            from: HostState::Silent {
                since: crate::UnixMillis::from_millis(SILENT_AT)
            }
        }]
    );
    assert!(pool.hosts["a"].available);
    assert_eq!(pool.host_state("a"), Some(HostState::Up));
}

#[test]
fn a_queued_job_moves_to_another_eligible_host_when_its_first_choice_goes_down() {
    let mut pool = pool_of(&["a", "b"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.submit(job("queued", 1)).unwrap();
    let id = JobId::new("queued");
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["a".into(), "b".into()]))
    );
    pool.contact("b", HostEvent::Answered, DOWN_AT);
    pool.tick(DOWN_AT);
    assert_eq!(
        pool.host_state("a"),
        Some(HostState::Down {
            since: crate::UnixMillis::from_millis(SILENT_AT)
        })
    );
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["b".into()]))
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
}

#[test]
fn a_queued_job_with_no_other_eligible_host_stays_queued_with_the_reason() {
    let mut a = host("a", "linux/amd64");
    a.kinds = vec![JobKind::Container];
    let mut b = host("b", "linux/arm64");
    b.kinds = vec![JobKind::Container];
    let mut pool = Pool::new(vec![a, b], 0).unwrap();
    let mut only_a = job("only-a", 1);
    only_a.platforms = Some(vec!["linux/amd64".into()]);
    pool.submit(only_a).unwrap();
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, DOWN_AT);
    pool.tick(DOWN_AT);
    let id = JobId::new("only-a");
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Waits("no eligible host answers: a down".into()))
    );
    assert!(pool.admit_next(|_| true).is_none());
    assert_eq!(pool.waiting_ids(), [id.clone()]);
    pool.contact("a", HostEvent::Answered, DOWN_AT + 1);
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["a".into()]))
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
    assert_eq!(
        pool.outlook(&id),
        None,
        "an admitted job is no longer queued"
    );
}

#[test]
fn a_host_that_has_not_answered_yet_is_not_placeable_but_is_not_down() {
    let mut pool = pool_of(&["a"]);
    pool.hosts.get_mut("a").unwrap().available = false;
    pool.submit(job("queued", 1)).unwrap();
    assert_eq!(
        pool.outlook(&JobId::new("queued")),
        Some(Outlook::Waits(
            "no eligible host answers: a unavailable".into()
        ))
    );
}

// r[verify sched.model-pin]
#[test]
fn a_pinned_tla_job_waits_for_its_host_and_is_never_moved() {
    let mut pool = pool_of(&["a", "b"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.submit_first(tla("resume", Some("a"))).unwrap();
    let id = JobId::new("resume");
    pool.contact("b", HostEvent::Answered, DOWN_AT);
    pool.tick(DOWN_AT);
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Waits(
            "pinned to a, which is not answering (a down)".into()
        ))
    );
    assert!(
        pool.admit_next(|_| true).is_none(),
        "b is idle but not its host"
    );
    pool.contact("a", HostEvent::Answered, DOWN_AT + 5);
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["a".into()]))
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
}

// r[verify sched.capacity]
#[test]
fn a_job_that_fits_no_configured_host_says_so() {
    let mut pool = pool_of(&["a"]);
    pool.submit(job("queued", 1)).unwrap();
    pool.hosts.get_mut("a").unwrap().kinds = vec![JobKind::Tla];
    assert_eq!(
        pool.outlook(&JobId::new("queued")),
        Some(Outlook::Waits(
            "no host fits kind, platforms, pin and capacity".into()
        ))
    );
}

#[test]
fn the_contact_state_of_a_saved_pool_survives_and_an_old_snapshot_reads_as_up() {
    let mut pool = pool_of(&["a"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.tick(SILENT_AT);
    let hold = QueueHold {
        since: crate::UnixMillis::from_millis(12),
        reason: "maintenance".into(),
    };
    pool.hold_for_deploy(hold.clone());
    let mut saved = serde_json::to_value(&pool).unwrap();
    assert_eq!(
        saved["contacts"]["a"],
        serde_json::json!({"last_seen_ms": 0, "state": {"Silent": {"since_ms": SILENT_AT}}})
    );
    assert_eq!(
        saved["deploy_hold"],
        serde_json::json!({"since_ms": 12, "reason": "maintenance"})
    );
    assert!(saved.get("placement_lease").is_none());
    let back: Pool = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(back.queue_hold(), Some(&hold));
    assert_eq!(
        back.host_state("a"),
        Some(HostState::Silent {
            since: crate::UnixMillis::from_millis(SILENT_AT)
        })
    );
    saved.as_object_mut().unwrap().remove("contacts");
    let old: Pool = serde_json::from_value(saved).unwrap();
    assert_eq!(old.host_state("a"), Some(HostState::Up));
}
