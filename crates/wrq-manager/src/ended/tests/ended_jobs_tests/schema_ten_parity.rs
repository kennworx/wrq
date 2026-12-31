// Compare every field of the 7,000 projected records in four bounded tests.
#[test]
fn ended_projection_fresh_parity_first_quarter() {
    compare_fresh_projection(0..1_750);
}

#[test]
fn ended_projection_fresh_parity_second_quarter() {
    compare_fresh_projection(1_750..3_500);
}

#[test]
fn ended_projection_fresh_parity_third_quarter() {
    compare_fresh_projection(3_500..5_250);
}

#[test]
fn ended_projection_fresh_parity_fourth_quarter() {
    compare_fresh_projection(5_250..7_000);
}

fn compare_fresh_projection(ids: std::ops::Range<usize>) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let fixture = crate::fixtures::basic(root.path()).unwrap();
    let mut job = fixture.state.jobs["job-1"].clone();
    job.phase = Phase::Ended;
    job.host = Some("fixture".into());
    let db = Connection::open_in_memory().unwrap();
    create_schema(&db).unwrap();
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
    let mut jobs = BTreeMap::new();
    for n in ids {
        let outcome = &outcomes[n % outcomes.len()];
        let job = history_job(&job, u64::try_from(n).unwrap(), outcome.as_ref());
        project(&tx, &job).unwrap();
        jobs.insert(job.id.clone(), job);
    }
    tx.commit().unwrap();
    assert_projection_rows(&db, &jobs);
}

fn assert_projection_rows(db: &Connection, jobs: &BTreeMap<String, crate::Job>) {
    let mut select = db.prepare("SELECT * FROM ended_jobs ORDER BY id").unwrap();
    let columns = select
        .column_names()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut rows = select.query([]).unwrap();
    let mut checked = 0;
    while let Some(row) = rows.next().unwrap() {
        let full = &jobs[row.get_ref("id").unwrap().as_str().unwrap()];
        checked += 1;
        let expected = parent_values(full);
        for (index, column) in columns.iter().enumerate() {
            if column != "tree" {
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
        assert_children(db, full);
    }
    assert_eq!(checked, jobs.len());
}
