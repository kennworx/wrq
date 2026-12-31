// r[verify sched.host-reclaim]
#[test]
fn configured_pool_lending_and_reclaim_stay_on_the_placed_host() {
    let placements = PlacementCalls::default();
    let mut rig = Rig::lending(Some(placements.clone()));
    for (id, host, now) in [("fill-a", "0", 1), ("fill-b", "1", 2), ("borrower", "0", 3)] {
        rig.submit(container(id));
        rig.step(now);
        assert_eq!(rig.job(id).host.as_deref(), Some(host));
    }
    {
        let calls = placements.lock().unwrap();
        let (host, start) = &calls[2];
        let share = start
            .admission
            .as_ref()
            .unwrap()
            .tests_pool
            .as_ref()
            .unwrap();
        assert_eq!(
            (
                host.as_str(),
                start.id.as_str(),
                share.ids.as_slice(),
                share.lent
            ),
            ("0", "borrower", &[0][..], true)
        );
    }
    rig.submit(container("cannot-borrow"));
    rig.step(4);
    assert_eq!(
        rig.job("cannot-borrow").phase,
        Phase::Queued,
        "the full host with lending off cannot lend its idle TLA CPU"
    );

    let model_b = crate::manager_tests::tla_submission();
    let b_id = model_b.id.clone();
    rig.submit(model_b);
    rig.step(5);
    assert_eq!(rig.job(&b_id).host.as_deref(), Some("1"));
    assert_eq!(rig.job(&b_id).cpu_ids, [0]);
    assert_eq!(
        placements.lock().unwrap().len(),
        4,
        "host B starts without moving the borrower on A"
    );

    let model_a = crate::manager_tests::quint_submission();
    let a_id = model_a.id.clone();
    rig.submit(model_a);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    for now in 6.. {
        rig.step(now);
        if rig.job(&a_id).attempt.is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "host A did not complete reclaim"
        );
        std::thread::yield_now();
    }
    let calls = placements.lock().unwrap();
    let [_, _, _, _, (move_host, moved), (start_host, started)] = calls.as_slice() else {
        panic!("expected one reclaim before the last start");
    };
    assert_eq!(
        (move_host.as_str(), moved.verb.as_str(), moved.id.as_str()),
        ("0", crate::runner_transport::MOVE_CPUSET, "borrower")
    );
    let target = moved.placement_move.as_ref().unwrap();
    assert_eq!(target.cpus, [1]);
    assert!(!target.lent);
    assert_eq!(
        (start_host.as_str(), started.id.as_str()),
        ("0", a_id.as_str())
    );
    assert_eq!(started.admission.as_ref().unwrap().cpus, [0]);
    assert_eq!(rig.job("borrower").phase, Phase::Running);
}

struct LostReclaimReply(Arc<dyn RunnerClient>);

impl RunnerClient for LostReclaimReply {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        let reply = self.0.call(request)?;
        if request.verb == crate::runner_transport::MOVE_CPUSET {
            bail!("runner received reclaim but its reply was lost");
        }
        Ok(reply)
    }
}

// r[verify sched.reclaim-loss]
#[test]
fn pool_reclaim_ambiguity_survives_restart_and_host_loss() {
    let moves = PlacementCalls::default();
    let mut rig = Rig::lending(Some(moves.clone()));
    let move_received = || {
        moves.lock().unwrap().iter().any(|(host, request)| {
            host == "0" && request.verb == crate::runner_transport::MOVE_CPUSET
        })
    };
    rig.silence("1");
    rig.step(30_000);
    rig.submit(container("fill"));
    rig.step(30_001);
    rig.submit(container("borrower"));
    rig.step(30_002);
    let borrower = JobId::new("borrower");
    let needs_confirmation = |rig: &Rig| {
        rig.pool().hosts["0"]
            .ledger
            .clone()
            .confirm_pool_start(&borrower, 30_002)
    };
    assert_eq!(rig.job("borrower").host.as_deref(), Some("0"));
    assert!(!needs_confirmation(&rig), "borrower started on lent CPUs");

    let remote = rig.remotes["0"].clone();
    rig.remotes
        .insert("0".into(), Arc::new(LostReclaimReply(remote)));
    let model = crate::manager_tests::tla_submission();
    let model_id = model.id.clone();
    rig.submit(model);
    let db = rusqlite::Connection::open(rig.root.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_reclaim BEFORE INSERT ON ledger_state
         BEGIN SELECT RAISE(ABORT, 'reclaim save refused'); END;",
    )
    .unwrap();
    let error =
        crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 30_003)
            .unwrap_err();
    assert!(format!("{error:#}").contains("reclaim save refused"));
    assert!(
        needs_confirmation(&rig),
        "the rejected save contained the reclaim marker"
    );
    // A snapshot of the log alone could miss a spawned move thread that has not run yet.
    rig.coordinator.pool_reclaims.join_all();
    assert!(!move_received(), "a reclaim RPC escaped a failed save");

    db.execute_batch("DROP TRIGGER refuse_reclaim").unwrap();
    rig.step(30_004);
    rig.coordinator.pool_reclaims.join_all();
    assert!(
        move_received(),
        "the reclaim was sent after the retry committed"
    );
    assert_eq!(rig.job(&model_id).phase, Phase::Queued);
    assert!(
        needs_confirmation(&rig),
        "in-memory ledger recorded ambiguity"
    );

    // Reopen without flushing the old coordinator or receiving move confirmation.
    let root = rig.root.path();
    rig.coordinator = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::load_pool(&root.join("pool.toml")).unwrap(),
        120_000,
    )
    .unwrap();
    assert!(
        needs_confirmation(&rig),
        "the borrower may be on tests CPUs after reopen"
    );
    rig.coordinator.start_contact_clocks(31_000);
    rig.silence("0");
    rig.step(62_000);
    rig.step(662_000);
    assert_eq!(rig.job("borrower").contact, JobContact::HostLost);
    let reserved = |rig: &Rig| {
        rig.pool().hosts["0"]
            .ledger
            .running()
            .iter()
            .any(|job| job.id == borrower && job.cpus.contains(&0) && job.tests_pool.is_none())
    };
    assert!(reserved(&rig), "reclaim did not release the lent CPUs");
    rig.answer("0");
    rig.step(663_000);
    assert!(reserved(&rig), "an answer is not cleanup proof");
    assert_eq!(rig.job(&model_id).phase, Phase::Queued);
    rig.ended.lock().unwrap().insert("borrower".into());
    rig.step(664_000);
    assert!(!reserved(&rig), "the owning runner proved cleanup");
}
