fn write_intent(path: &std::path::Path, previous: &str, target: &str, schema: u32) {
    wrq_runner::snapshot_db::publish(path, |db| {
        db.execute_batch(
            "CREATE TABLE intent(id INTEGER PRIMARY KEY, previous TEXT NOT NULL, target TEXT NOT NULL,
                ledger_schema INTEGER NOT NULL, interrupted INTEGER NOT NULL, admitted_count INTEGER NOT NULL) STRICT;
             CREATE TABLE admitted(position INTEGER PRIMARY KEY, job_id TEXT NOT NULL UNIQUE) STRICT;",
        )?;
        db.execute(
            "INSERT INTO intent VALUES(1,?,?,?,0,0)",
            rusqlite::params![previous, target, schema],
        )?;
        Ok(())
    }).unwrap();
}
