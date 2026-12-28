fn make_legacy(root: &Path, path: &Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA user_version=8;
         CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
         CREATE TABLE ended_jobs (id TEXT PRIMARY KEY, json TEXT NOT NULL);",
    )
    .unwrap();
    let mut active = serde_json::to_value(crate::store_tests::state()).unwrap();
    active["ended_jobs_split"] = true.into();
    db.execute(
        "INSERT INTO state(id,json) VALUES(1,?1)",
        [active.to_string()],
    )
    .unwrap();
    let fixture_root = root.join("fixture");
    std::fs::create_dir(&fixture_root).unwrap();
    let fixture = crate::fixtures::basic(&fixture_root).unwrap();
    let mut job = fixture.state.jobs["job-1"].clone();
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    job.source.project = "science".into();
    job.source.branch = Some("topic".into());
    job.source.worktree = "/src/topic".into();
    job.host = Some("fixture".into());
    let tx = db.unchecked_transaction().unwrap();
    for n in 0..129 {
        let mut job = job.clone();
        job.id = format!("ended-{n:03}");
        job.ended_ms = Some(n);
        if n == 127 {
            let mut status = crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(
                &job.id,
                0,
                &[],
            ));
            status.host = "attempt-host".into();
            status.ended_ms = Some(n);
            status.memory_limit = 64 << 20;
            job.ended_ms = None;
            job.cpu_ids = vec![4, 5];
            job.attempt = Some(status);
        }
        if n == 126 {
            job.admitted = Some(crate::Admitted {
                cpus: 3,
                cpu_rounded_from: None,
                cpu_rounding: None,
                pool_size: None,
                pool_lent: false,
                memory_mib: 32,
                cap_secs: None,
                disk_cap_mib: None,
            });
            job.ended_ms = None;
            job.submitted_ms = n;
        }
        tx.execute(
            "INSERT INTO ended_jobs(id,json) VALUES(?1,?2)",
            params![job.id, serde_json::to_string(&job).unwrap()],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

fn projected(db: &Connection) -> u32 {
    db.query_row("SELECT count(kind) FROM ended_jobs", [], |row| row.get(0))
        .unwrap()
}

fn checksums(db: &Connection) -> BTreeMap<String, sha2::digest::Output<Sha256>> {
    // This is the legacy reader's exact SELECT, including after schema 9 and after backfill.
    let mut statement = db.prepare("SELECT id,json FROM ended_jobs").unwrap();
    statement
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            Ok((id, Sha256::digest(json.as_bytes())))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn edit_outcome(db: &Connection, id: &str, outcome: &Outcome) {
    let json: String = db
        .query_row("SELECT json FROM ended_jobs WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .unwrap();
    let mut job: crate::Job = serde_json::from_str(&json).unwrap();
    job.outcome = Some(outcome.clone());
    db.execute(
        "UPDATE ended_jobs SET json=?1 WHERE id=?2",
        params![serde_json::to_string(&job).unwrap(), id],
    )
    .unwrap();
}
