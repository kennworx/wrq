use crate::snapshot_db::{load, open, publish, publish_noclobber, update};
use rusqlite::Connection;
use std::io::ErrorKind;

fn create(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE events(seq INTEGER PRIMARY KEY) STRICT; INSERT INTO events VALUES(1)",
    )
}

fn last(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT max(seq) FROM events", [], |row| row.get(0))
}

#[test]
fn readers_keep_a_whole_generation_when_publication_fails_or_races() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("publication.sqlite");
    assert_eq!(open(&path).unwrap_err().kind(), ErrorKind::NotFound);
    publish_noclobber(&path, create).unwrap();
    let first = open(&path).unwrap();
    assert_eq!(last(&first).unwrap(), 1);
    update(&path, |db| db.execute_batch("INSERT INTO events VALUES(2)")).unwrap();
    assert_eq!(last(&first).unwrap(), 1);
    assert_eq!(load(&path, last).unwrap(), 2);
    assert_eq!(
        publish_noclobber(&path, create).unwrap_err().kind(),
        ErrorKind::AlreadyExists
    );
    publish(&path, |db| {
        create(db)?;
        db.execute_batch("INSERT INTO events VALUES(1)")
    })
    .unwrap_err();
    assert_eq!(load(&path, last).unwrap(), 2);
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn an_invalid_generation_is_not_an_empty_or_missing_store() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("publication.sqlite");
    std::fs::write(&path, b"corrupt").unwrap();
    assert_ne!(load(&path, last).unwrap_err().kind(), ErrorKind::NotFound);
    update(&path, create).unwrap_err();
    assert_eq!(std::fs::read(&path).unwrap(), b"corrupt");
    std::fs::write(&path, b"").unwrap();
    assert_eq!(open(&path).unwrap_err().kind(), ErrorKind::InvalidData);
    publish(&path, create).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    open(&link).unwrap_err();
    update(&link, create).unwrap_err();
    assert_eq!(load(&path, last).unwrap(), 1);
}
