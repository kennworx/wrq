use super::*;

#[test]
fn image_use_preflight_does_not_hold_the_admission_guard() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    let admission = coordinator.state.ledger.admit_all().pop().unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.cpu_ids.clone_from(&admission.cpus);
    job.attempt_number = 2;
    let runner = Runner::new(root.join("attempts"), RunnerConfig::default()).unwrap();
    fs::write(
        job.tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    fake.image("alpine:3.20", &job.tree);
    let inspected = root.join("inspected");
    let release = root.join("release");
    let inspected_clone = inspected.clone();
    let release_clone = release.clone();
    fake.on_call(move |_, op| {
        if op == "inspect_image alpine:3.20" {
            let _ = fs::write(&inspected_clone, "");
            for _ in 0..200 {
                if release_clone.exists() {
                    break;
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
        }
        None
    });
    let lock = &coordinator.admission_lock;
    let (sampled, available) = std::thread::scope(|scope| {
        let start = scope.spawn(|| {
            start_local_job(
                &crate::forge_adapter::Forgejo,
                &runner,
                &job,
                &admission,
                None,
                None,
                lock,
                None,
            )
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !inspected.is_file() && !start.is_finished() && Instant::now() < until {
            std::thread::yield_now();
        }
        let sampled = inspected.is_file();
        let available = lock.try_write().is_ok();
        fs::write(&release, "").unwrap();
        start.join().unwrap().unwrap();
        (sampled, available)
    });
    runner.cancel(&job.launch_id()).unwrap();
    assert!(
        sampled,
        "fixture did not reach the pre-launch image inspection"
    );
    assert!(available, "optional inspection held the admission guard");
    let db = rusqlite::Connection::open(root.join("attempts/image-uses.sqlite")).unwrap();
    let identity: (String, String) = db
        .query_row("SELECT job,attempt FROM image_uses", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(identity, (job.id.clone(), job.launch_id()));
}
