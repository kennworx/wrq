fn coverage_db(root: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(root.join("image-use-coverage.sqlite")).unwrap()
}

fn exact_use(root: &Path, id: &str) -> Option<i64> {
    use rusqlite::OptionalExtension as _;
    let query = "SELECT last_ms FROM exact_image_uses WHERE image_id=?1";
    coverage_db(root)
        .query_row(query, [id], |row| row.get(0))
        .optional()
        .unwrap()
}

fn pending_image_uses(root: &Path) -> u32 {
    coverage_db(root)
        .query_row("SELECT count(*) FROM pending", [], |row| row.get(0))
        .unwrap()
}

fn assert_image_use_unknown(runner: &Runner) {
    let journal = runner.image_use_coverage().unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
}

#[test]
fn compose_image_receipt_uses_the_refreshed_id_at_create_and_launch() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = fixture("exit 0");
    let runner = Runner::open_combined(dir.path(), plain.config().clone()).unwrap();
    let tree = dir.path().join("tree");
    fs::write(tree.join("compose.yml"), "services: {job: {image: local:current, pull_policy: always, depends_on: [db]}, db: {image: local:db, volumes: ['data:/data']}}\nvolumes: {data: {}}\n").unwrap();
    let inspect = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    fake.image("local:current", &tree);
    let old = inspect("local:current");
    fs::write(tree.join("next"), "new").unwrap();
    fake.image("local:next", &tree);
    let new = inspect("local:next");
    fs::write(tree.join("db-only"), "db").unwrap();
    fake.image("local:db", &tree);
    let sidecar = inspect("local:db");
    assert_ne!(old, new);
    assert_ne!(sidecar, new);
    fake.on_call(|engine, op| {
        if op.starts_with("compose ") && op.contains(" create --") && op.ends_with(" job") {
            let reply = engine.docker(&["tag", "local:next", "local:current"]);
            if reply.code != 0 {
                return Some(Err(std::io::Error::other(reply.stderr)));
            }
        }
        None
    });
    let journal = runner.image_use_coverage().unwrap();
    let before = journal.unknown_through_ms().unwrap();
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(exact_use(dir.path(), &old), None);
    assert!(exact_use(dir.path(), &new) >= before);
    assert!(exact_use(dir.path(), &sidecar) >= before);
    assert_eq!(journal.unknown_through_ms().unwrap(), before);
    // The durable roster retains the earlier create time.
    let receipt_path = runner
        .directory("acceptance")
        .join("compose-image-roster.sqlite");
    let created: i64 = wrq_runner::snapshot_db::load(&receipt_path, |db| {
        db.query_row("SELECT used_ms FROM compose_create", [], |row| row.get(0))
    })
    .unwrap();
    assert!(exact_use(dir.path(), &new).unwrap() > created);
    assert!(exact_use(dir.path(), &sidecar).unwrap() > created);
    assert_eq!(pending_image_uses(dir.path()), 0);
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.contains(" create --no-build job")));
    for tag in ["local:next", "local:current", "local:db", &old] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

#[test]
fn compose_image_receipt_launch_after_restart_records_backing_ids_and_engine_times() {
    check_launch_image_receipt("exact");
}

#[test]
fn compose_image_receipt_launch_keeps_unverified_rosters_unknown() {
    for case in [
        "missing-receipt",
        "short-receipt",
        "wrong-service",
        "unowned",
        "partial",
    ] {
        check_launch_image_receipt(case);
    }
}

#[test]
fn compose_image_receipt_launch_keeps_unconfirmed_or_uncommitted_use_unknown() {
    for case in ["no-start", "lost-start", "disk-error"] {
        check_launch_image_receipt(case);
    }
}

fn check_launch_image_receipt(case: &str) {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = fixture("exit 0");
    let config = plain.config().clone();
    let runner = Runner::open_combined(dir.path(), config.clone()).unwrap();
    let tree = dir.path().join("tree");
    fs::write(
        tree.join("compose.yml"),
        "services: {job: {image: local:main, depends_on: [db]}, db: {image: local:db}}\n",
    )
    .unwrap();
    let image = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    fake.image("local:main", &tree);
    let main = image("local:main");
    fs::write(tree.join("db-only"), "db").unwrap();
    fake.image("local:db", &tree);
    let db = image("local:db");
    assert_ne!(main, db);
    let prepared = runner
        .prepare_placement(
            RunRequest {
                id: "acceptance",
                tree: &tree,
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            253_402_300_799_999,
        )
        .unwrap();
    drop(runner);
    assert!(Runner::placement_prepared(&prepared));
    let created = exact_use(dir.path(), &main).unwrap();
    assert_eq!(exact_use(dir.path(), &db), Some(created));
    assert_eq!(pending_image_uses(dir.path()), 0);
    docker(&["tag", "local:db", "local:main"]);
    let runner = Runner::open_combined(dir.path(), config).unwrap();
    let _ready = mark_placement_enforcer_ready(dir.path(), runner.instance());
    let receipt_path = runner
        .directory("acceptance")
        .join("compose-image-roster.sqlite");
    if case == "missing-receipt" {
        fs::remove_file(&receipt_path).unwrap();
    }
    if matches!(case, "short-receipt" | "wrong-service") {
        let sql = if case == "short-receipt" {
            "DELETE FROM compose_roster WHERE container_id=?1"
        } else {
            "UPDATE compose_roster SET service='other' WHERE container_id=?1"
        };
        let db = rusqlite::Connection::open(&receipt_path).unwrap();
        let id = prepared.main_container_id.as_deref().unwrap();
        assert_eq!(db.execute(sql, [id]).unwrap(), 1);
    }
    if case == "disk-error" {
        coverage_db(dir.path())
            .execute_batch(
                "CREATE TRIGGER fail_launch BEFORE DELETE ON pending
            BEGIN SELECT RAISE(ABORT, 'cannot write launch evidence'); END;",
            )
            .unwrap();
    }
    if case == "unowned" {
        docker(&[
            "create",
            "--name",
            "unowned",
            "--label",
            &format!("com.docker.compose.project={}", prepared.project_name),
            "local:main",
        ]);
    }
    shim_compose_start(&fake, case);
    let launched = runner
        .launch_placement("acceptance", runner.instance(), u64::MAX)
        .unwrap();
    if case == "exact" {
        assert_eq!(launched.phase, Phase::Running);
        assert_launch_image_times(dir.path(), &runner, created, [&main, &db]);
        assert_eq!(pending_image_uses(dir.path()), 0);
    } else {
        assert_image_use_unknown(&runner);
        assert_eq!(pending_image_uses(dir.path()), 1, "{case}");
        assert_eq!(exact_use(dir.path(), &main), Some(created), "{case}");
        assert_eq!(exact_use(dir.path(), &db), Some(created), "{case}");
    }
    if case == "unowned" {
        assert_eq!(fake.docker(&["rm", "--force", "unowned"]).code, 0);
    }
    let _ = cancel_patiently(&runner, "acceptance");
    for tag in ["local:main", "local:db", &main] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

 fn mark_placement_enforcer_ready(root: &Path, instance: &str) -> fs::File {
    let expiry = root.join("placement-expiry");
    fs::create_dir_all(&expiry).unwrap();
    let ready = expiry.join("settlement-ready");
    let engine = docker(&["info", "--format", "{{.DockerRootDir}}"]);
    fs::write(&ready, format!("{instance}\n{engine}")).unwrap();
    let ready = fs::OpenOptions::new().write(true).open(ready).unwrap();
    ready.try_lock().unwrap();
    ready
}

fn shim_compose_start(fake: &wrq_runner::MockEngine, case: &str) {
    let case = case.to_owned();
    fake.on_compose(move |engine, args| {
        let joined = args.join(" ");
        if joined.ends_with(" start job") {
            if case == "no-start" {
                return Some(Ok(std::process::Command::new("true").output().unwrap()));
            }
            engine.clear_compose_hook();
            let refs: Vec<&str> = std::iter::once("compose")
                .chain(args.iter().map(String::as_str))
                .collect();
            let reply = engine.docker(&refs);
            if reply.code != 0 {
                return Some(Err(std::io::Error::other(reply.stderr)));
            }
            if case == "partial" {
                if let Some(project) = args
                    .windows(2)
                    .find(|w| w[0] == "-p" || w[0] == "--project-name")
                    .map(|w| &w[1])
                {
                    let _ = engine.docker(&["rm", "--force", &format!("{project}-db-1")]);
                }
            } else if case == "lost-start" {
                return Some(Err(std::io::Error::other("lost start reply")));
            }
            return Some(Ok(std::process::Command::new("true").output().unwrap()));
        }
        None
    });
}

fn assert_launch_image_times(root: &Path, runner: &Runner, created: i64, expected: [&str; 2]) {
    let ids = runner.resources("acceptance").unwrap();
    let mut args = vec!["inspect"];
    args.extend(ids.iter().map(String::as_str));
    let objects: Vec<serde_json::Value> = serde_json::from_str(&docker(&args)).unwrap();
    let backing: std::collections::BTreeSet<_> = objects
        .iter()
        .map(|object| {
            object
                .get("Image")
                .and_then(serde_json::Value::as_str)
                .unwrap()
        })
        .collect();
    assert_eq!(backing, expected.into_iter().collect());
    assert_eq!(objects.len(), 2);
    for object in objects {
        let id = object
            .get("Image")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        let timestamp = object
            .pointer("/State/StartedAt")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        let started = chrono::DateTime::parse_from_rfc3339(timestamp)
            .unwrap()
            .timestamp_millis();
        assert!(started > created);
        assert_eq!(
            exact_use(root, id),
            Some(started),
            "launch must record Docker's start time for {id}"
        );
    }
}

#[test]
fn compose_image_receipt_keeps_incomplete_unanswered_or_unsaved_create_unknown() {
    for case in ["partial", "missing-id", "lost-create", "disk-error"] {
        let fake = wrq_runner::MockEngine::install();
        let (dir, plain, job) = fixture("exit 0");
        let config = plain.config().clone();
        let runner = Runner::open_combined(dir.path(), config.clone()).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services: {job: {image: alpine:3.20, depends_on: [db]}, db: {image: alpine:3.20}}\n",
        )
        .unwrap();
        if case != "missing-id" {
            fake.image("alpine:3.20", &dir.path().join("tree"));
        }
        let case_owned = case.to_owned();
        fake.on_compose(move |engine, args| {
            let joined = args.join(" ");
            if joined.ends_with(" create --no-build job") {
                engine.clear_compose_hook();
                let refs: Vec<&str> = std::iter::once("compose")
                    .chain(args.iter().map(String::as_str))
                    .collect();
                let reply = engine.docker(&refs);
                if reply.code != 0 {
                    return Some(Err(std::io::Error::other(reply.stderr)));
                }
                if case_owned == "partial" {
                    if let Some(project) = args
                        .windows(2)
                        .find(|w| w[0] == "-p" || w[0] == "--project-name")
                        .map(|w| &w[1])
                    {
                        let _ = engine.docker(&["rm", "--force", &format!("{project}-db-1")]);
                    }
                } else if case_owned == "lost-create" {
                    return Some(Err(std::io::Error::other("lost create reply")));
                }
                return Some(Ok(std::process::Command::new("true").output().unwrap()));
            }
            if joined.ends_with(" start job") {
                return Some(Ok(std::process::Command::new("true").output().unwrap()));
            }
            None
        });
        if case == "disk-error" {
            coverage_db(dir.path())
                .execute_batch(
                    "CREATE TRIGGER fail_receipt BEFORE INSERT ON exact_image_uses
                    BEGIN SELECT RAISE(ABORT, 'cannot write receipt'); END;",
                )
                .unwrap();
        }
        start(&dir, &runner, &job);
        let _ = cancel_patiently(&runner, "acceptance");
        drop(runner);
        let runner = Runner::open_combined(dir.path(), config).unwrap();
        assert_image_use_unknown(&runner);
        let query = "SELECT count(*) FROM exact_image_uses";
        let count: u32 = coverage_db(dir.path())
            .query_row(query, [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
        assert_eq!(
            pending_image_uses(dir.path()),
            if case == "lost-create" { 1 } else { 2 }
        );
        if case != "missing-id" {
            assert_eq!(fake.docker(&["image", "rm", "alpine:3.20"]).code, 0);
        }
    }
}
