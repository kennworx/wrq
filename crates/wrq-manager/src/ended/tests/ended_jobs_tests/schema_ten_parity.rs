// Compare every field of the original 7,000 rows without making one test
// backfill and compare the whole history under the gate's 10 s limit.
#[test]
fn ended_projection_schema_ten_parity_first_quarter() {
    compare_schema_ten_projection(0..1_750);
}

#[test]
fn ended_projection_schema_ten_parity_second_quarter() {
    compare_schema_ten_projection(1_750..3_500);
}

#[test]
fn ended_projection_schema_ten_parity_third_quarter() {
    compare_schema_ten_projection(3_500..5_250);
}

#[test]
fn ended_projection_schema_ten_parity_fourth_quarter() {
    compare_schema_ten_projection(5_250..7_000);
}

fn compare_schema_ten_projection(ids: std::ops::Range<usize>) {
    let count = ids.len();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let db = Connection::open(&path).unwrap();
    let job = db
        .query_row("SELECT json FROM ended_jobs LIMIT 1", [], |row| {
            row.get::<_, String>(0)
        })
        .map(|json| serde_json::from_str::<crate::Job>(&json).unwrap())
        .unwrap();
    db.execute_batch(include_str!("../../ended_jobs.sql"))
        .unwrap();
    db.execute_batch("DELETE FROM ended_jobs; PRAGMA user_version=9;")
        .unwrap();
    let outcomes = [
        None,
        Some(Outcome::Passed),
        Some(Outcome::Unexpected),
        Some(Outcome::Failed(17)),
        Some(Outcome::Oom),
        Some(Outcome::Timeout),
        Some(Outcome::Cancelled),
        Some(Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::Cap,
            "disk cap",
        ))),
        Some(Outcome::Error("lost contact".into())),
    ];
    let tx = db.unchecked_transaction().unwrap();
    for n in ids {
        let outcome = &outcomes[n % outcomes.len()];
        let record = history_job(&job, u64::try_from(n).unwrap(), outcome.as_ref());
        tx.execute(
            "INSERT INTO ended_jobs(id,json,kind) VALUES(?1,?2,'container')",
            params![record.id, serde_json::to_string(&record).unwrap()],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let before = checksums(&db);
    drop(db);
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    // This exercises commit and reopen, not power-loss durability of the synthetic fixture.
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        super::SCHEMA
    );
    assert_eq!(
        db.query_row("SELECT count(projection_sha256) FROM ended_jobs", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    drop(db);
    drop(store);
    let _store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    for _ in 1..count / 64 {
        assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    }
    assert_eq!(backfill_batch(&mut db).unwrap(), count % 64);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_schema_ten_rows(&db, count, &before);
}

fn assert_schema_ten_rows(
    db: &Connection,
    count: usize,
    before: &BTreeMap<String, sha2::digest::Output<Sha256>>,
) {
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM ended_jobs e JOIN ended_job_keys k ON k.job_id=e.id
        WHERE k.cursor_ms=e.cursor_ms AND k.worktree=e.worktree AND k.stats_end_ms=e.stats_end_ms
        AND k.counted_outcome IS e.counted_outcome",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        u32::try_from(count).unwrap()
    );
    let mut select = db.prepare("SELECT * FROM ended_jobs ORDER BY id").unwrap();
    let columns = select
        .column_names()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut rows = select.query([]).unwrap();
    let mut checked = 0;
    while let Some(row) = rows.next().unwrap() {
        let json: String = row.get("json").unwrap();
        let full: crate::Job = serde_json::from_str(&json).unwrap();
        let digest = Sha256::digest(json.as_bytes());
        assert_eq!(digest, before[&full.id]);
        for checksum in [
            "projection_sha256",
            "projection_v11_sha256",
            "projection_v12_sha256",
            "projection_v13_sha256",
            "projection_v14_sha256",
            "projection_v15_sha256",
            "projection_v16_sha256",
            "projection_v17_sha256",
            "projection_v18_sha256",
            "projection_v19_sha256",
            "projection_v20_sha256",
            "projection_v21_sha256",
        ] {
            assert_eq!(
                row.get_ref(checksum).unwrap().as_blob().unwrap(),
                &digest[..]
            );
        }
        checked += 1;
        let expected = parent_values(&full);
        for (index, column) in columns.iter().enumerate() {
            if !matches!(
                column.as_str(),
                "json"
                    | "projection_sha256"
                    | "projection_v11_sha256"
                    | "projection_v12_sha256"
                    | "projection_v13_sha256"
                    | "projection_v14_sha256"
                    | "projection_v15_sha256"
                    | "projection_v16_sha256"
                    | "projection_v17_sha256"
                    | "projection_v18_sha256"
                    | "projection_v19_sha256"
                    | "projection_v20_sha256"
                    | "projection_v21_sha256"
                    | "tree"
            ) {
                let value = expected
                    .get(column)
                    .unwrap_or_else(|| panic!("no parity expectation for {column}"));
                assert_eq!(
                    sql_value(row.get_ref(index).unwrap()),
                    *value,
                    "{}: {column}",
                    full.id
                );
            }
        }
        assert_children(db, &full);
    }
    assert_eq!(checked, count);
}

#[test]
fn ended_projection_legacy_attempt_edits_and_deletes_invalidate_children() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    let id = "ended-000";
    let sql = "SELECT attempt,exit_code FROM ended_job_attempts WHERE job_id=? ORDER BY position";
    let ready = |db: &Connection| {
        db.query_row(
            "SELECT e.projection_sha256 IS NOT NULL AND k.cursor_ms IS NOT NULL
             FROM ended_jobs e JOIN ended_job_keys k ON e.id=k.job_id WHERE e.id=?",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    };
    let mut end = serde_json::json!({"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2});
    let insert = "INSERT INTO attempt_ends(job,attempt,json) VALUES(?1,0,?2)";
    let staged = pending(&db).unwrap();
    db.execute(insert, params![id, end.to_string()]).unwrap();
    write_batch(&mut db, &staged).unwrap();
    assert!(ready(&db));
    assert_eq!(child_rows(&db, sql, id), [serde_json::json!([0, 7])]);
    assert_eq!(
        store.job_by_id(id, None).unwrap().unwrap().attempts[0].exit_code,
        Some(7)
    );
    end["exit_code"] = 8.into();
    db.execute(
        "UPDATE attempt_ends SET json=?2 WHERE job=?1",
        params![id, end.to_string()],
    )
    .unwrap();
    assert!(!ready(&db));
    assert!(child_rows(&db, sql, id).is_empty());
    backfill_batch(&mut db).unwrap();
    assert_eq!(child_rows(&db, sql, id), [serde_json::json!([0, 8])]);
    edit_outcome(&db, id, &Outcome::Oom);
    assert!(!ready(&db));
    assert!(child_rows(&db, sql, id).is_empty());
    backfill_batch(&mut db).unwrap();
    db.execute("DELETE FROM attempt_ends WHERE job=?", [id])
        .unwrap();
    assert!(!ready(&db));
    assert!(child_rows(&db, sql, id).is_empty());
    backfill_batch(&mut db).unwrap();
    db.execute(insert, params![id, end.to_string()]).unwrap();
    assert!(!ready(&db));
    backfill_batch(&mut db).unwrap();
    assert_eq!(child_rows(&db, sql, id), [serde_json::json!([0, 8])]);
    db.execute("DELETE FROM ended_jobs WHERE id=?", [id])
        .unwrap();
    assert!(child_rows(&db, sql, id).is_empty());
}
