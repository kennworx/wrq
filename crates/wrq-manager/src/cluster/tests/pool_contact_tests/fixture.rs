struct Rig {
    coordinator: Manager<SqliteStore>,
    remotes: Runners,
    tasks: crate::pool_service::Tasks,
    last_step: Option<(u64, std::time::Instant)>,
    answering: BTreeMap<String, Arc<AtomicBool>>,
    ended: Arc<Mutex<BTreeSet<String>>>,
    verbs: Arc<Mutex<Vec<String>>>,
    root: tempfile::TempDir,
}

impl Rig {
    /// A pool of one host per platform, named "0", "1", ..., all answering.
    fn new(platforms: &[&str]) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let pool = crate::pool_config_tests::pool(platforms);
        Self::open(root, pool, None)
    }

    fn lending(placements: Option<PlacementCalls>) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let config = "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[tla]\ntlx_rev='abc'\n";
        fs::write(
            root.path().join("a.toml"),
            format!("lend_tla_as_pool=true\n{config}"),
        )
        .unwrap();
        fs::write(root.path().join("b.toml"), config).unwrap();
        let path = root.path().join("pool.toml");
        let entry = |name, config| {
            format!("[[hosts]]\nname='{name}'\ncontext='fake-{name}'\nplatform='linux/amd64'\nkinds=['container','tla','quint']\nconfig='{config}.toml'\n")
        };
        fs::write(&path, entry("0", "a") + &entry("1", "b")).unwrap();
        let pool = crate::load_pool(&path).unwrap();
        Self::open(root, pool, placements)
    }

    fn open(
        root: tempfile::TempDir,
        pool: wrq_core::Pool,
        placements: Option<PlacementCalls>,
    ) -> Self {
        let mut coordinator = Manager::open_pool(
            SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            pool,
            120_000,
        )
        .unwrap();
        coordinator.start_contact_clocks(0);
        let ended = Arc::new(Mutex::new(BTreeSet::new()));
        let verbs = Arc::new(Mutex::new(Vec::new()));
        let mut remotes = Runners::new();
        let mut answering = BTreeMap::new();
        for name in coordinator.state.pool.as_ref().unwrap().hosts.keys() {
            let flag = Arc::new(AtomicBool::new(true));
            answering.insert(name.clone(), flag.clone());
            let fake = Fake {
                host: name.clone(),
                answering: flag,
                ended: ended.clone(),
                started: Mutex::default(),
                verbs: verbs.clone(),
                placements: placements.clone(),
            };
            remotes.insert(name.clone(), Arc::new(fake) as Arc<dyn RunnerClient>);
        }
        Self {
            coordinator,
            remotes,
            tasks: BTreeMap::new(),
            last_step: None,
            answering,
            ended,
            verbs,
            root,
        }
    }

    fn submit(&mut self, submission: crate::Submission) {
        let mut request = crate::Request::new("submit");
        request.submission = Some(submission);
        self.coordinator.handle(&request, 0).unwrap();
    }

    /// Wait for every runner call in flight and count each as seen at `now_ms`, as the service
    /// does within a tenth of a second of the call.
    fn settle(&mut self, now_ms: u64) {
        for (id, task) in std::mem::take(&mut self.tasks) {
            let result = task.join().unwrap();
            crate::pool_service::settle_task(&mut self.coordinator, &id, result, now_ms).unwrap();
        }
    }

    /// One pass of the service loop at `now_ms`: the inventory calls, then the tick.
    fn step(&mut self, now_ms: u64) {
        // Advance both ticks together, without rewinding retries when wall time goes back.
        let at = match self.last_step {
            Some((previous_ms, previous)) => {
                previous + std::time::Duration::from_millis(now_ms.saturating_sub(previous_ms))
            }
            None => wrq_runner::clock::std_instant(),
        };
        self.last_step = Some((now_ms, at));
        let now = wrq_core::UnixMillis::from_millis(now_ms);
        crate::pool_service::refresh(&mut self.coordinator, &self.remotes, &mut self.tasks)
            .unwrap();
        self.settle(now_ms);
        crate::pool_service::tick_at(
            &mut self.coordinator,
            &self.remotes,
            &mut self.tasks,
            now,
            at,
        )
        .unwrap();
        self.settle(now_ms);
        if self.coordinator.state.jobs.values().any(|job| {
            job.placement_lease.is_none()
                && job
                    .placement_preparation
                    .as_ref()
                    .is_some_and(|pending| pending.ready)
        }) {
            crate::pool_service::tick_at(
                &mut self.coordinator,
                &self.remotes,
                &mut self.tasks,
                now,
                at,
            )
            .unwrap();
            self.settle(now_ms);
        }
    }

    fn silence(&self, host: &str) {
        self.answering[host].store(false, Ordering::SeqCst);
    }

    fn answer(&self, host: &str) {
        self.answering[host].store(true, Ordering::SeqCst);
    }

    fn pool(&self) -> &wrq_core::Pool {
        self.coordinator.state.pool.as_ref().unwrap()
    }

    fn job(&self, id: &str) -> &crate::Job {
        &self.coordinator.state.jobs[id]
    }

    fn called(&self, call: &str) -> bool {
        self.verbs.lock().unwrap().iter().any(|seen| seen == call)
    }
}

fn container(id: &str) -> crate::Submission {
    let mut submission = crate::manager_tests::submission();
    submission.id = id.into();
    submission.lease = None;
    // The one general CPU fills the host for container jobs.
    submission
}
