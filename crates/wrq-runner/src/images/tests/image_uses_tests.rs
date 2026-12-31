use super::*;
use std::fs;

#[test]
fn image_use_recording_is_additive_and_does_not_synthesize_old_rows() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let old = crate::retention_tests::attempt();
    let mut saved = serde_json::to_value(&old).unwrap();
    saved.as_object_mut().unwrap().remove("built_images");
    let attempt: crate::Attempt = serde_json::from_value(saved).unwrap();
    assert_eq!(attempt.id, old.id);
    let site = UseSite {
        root: root.path(),
        project: &attempt.source_project,
        job: &attempt.id,
        scope: Scope::Attempt(&attempt.id),
    };
    site.built(vec![("mutable:latest".into(), "mutable:latest".into())]);
    let path = root.path().join("image-uses.sqlite");
    assert!(!path.exists());
    let id = format!("sha256:{}", "0".repeat(64));
    site.built(vec![(id.clone(), "accepted:latest".into())]);
    let db = Connection::open(path).unwrap();
    db.execute("UPDATE image_uses SET first_ms=1,last_ms=1", [])
        .unwrap();
    site.built(vec![(id, "accepted:latest".into())]);
    let times: (i64, i64, u32) = db
        .query_row(
            "SELECT first_ms,last_ms,count(*) FROM image_uses",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(times.0, 1);
    assert!(times.1 > 1);
    assert_eq!(times.2, 1);
}

#[test]
fn image_retention_inputs_require_positive_finality_and_aggregate_base_use() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        Runner::open(root.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let db_path = runner.root.join("image-uses.sqlite");
    let final_jobs = BTreeSet::from(["finished".into()]);
    assert_eq!(
        runner.image_retention_inputs(&final_jobs).unwrap(),
        crate::ImageRetentionInputs::default()
    );
    assert!(
        !db_path.exists(),
        "reading old state must not create the database"
    );
    drop(Connection::open(&db_path).unwrap());
    assert_eq!(
        runner.image_retention_inputs(&final_jobs).unwrap(),
        crate::ImageRetentionInputs::default()
    );
    let base = "demo-ci:1.99.1-22-amd64";
    let wrq = "wrq-job:fixture";
    for tag in [base, wrq] {
        fake.image(tag, root.path());
    }
    let id = |tag: &str| {
        docker::inspect_images(&[tag.into()])
            .unwrap()
            .pop()
            .unwrap()
            .id
    };
    let base_id = id(base);
    let wrq_id = id(wrq);
    let ready = UseSite {
        root: &runner.root,
        project: "demo",
        job: "finished",
        scope: Scope::Build {
            key: "key",
            generation: 12,
        },
    };
    let waiting = UseSite {
        project: "wrq",
        job: "awaiting-finality",
        scope: Scope::Build {
            key: "key",
            generation: 13,
        },
        ..ready
    };
    ready.bases(BTreeSet::from([base.into()]));
    waiting.bases(BTreeSet::from([base.into(), wrq.into()]));
    // The same immutable ID can be both a receipt-backed output and a later base.
    ready.built(vec![(base_id.clone(), base.into())]);
    waiting.built(vec![(wrq_id.clone(), wrq.into())]);
    UseSite {
        scope: Scope::Attempt("finished-1"),
        ..ready
    }
    .built(vec![(wrq_id.clone(), wrq.into())]);
    let db = Connection::open(db_path).unwrap();
    db.execute_batch("UPDATE image_uses SET first_ms=1, last_ms=500; UPDATE image_uses SET last_ms=900 WHERE project='demo';").unwrap();
    let advisory = runner.image_retention_inputs(&BTreeSet::new()).unwrap();
    assert_eq!(
        advisory.base_last_ms,
        [(base_id.clone(), 900), (wrq_id, 500)].into()
    );
    assert_eq!(advisory.finished_builds, BTreeSet::new());
    let confirmed = runner.image_retention_inputs(&final_jobs).unwrap();
    assert_eq!(confirmed.finished_builds, BTreeSet::from([base_id]));
    db.execute("UPDATE image_uses SET last_ms=-1 WHERE role='base'", [])
        .unwrap();
    assert!(runner.image_retention_inputs(&final_jobs).is_err());
}

#[test]
fn image_use_pruning_cancelled_in_the_transaction_rolls_back_rows_and_cursor() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        Runner::open(root.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let ids = [1, 2].map(|i| format!("sha256:{i:064x}"));
    UseSite {
        root: &runner.root,
        project: "project",
        job: "job",
        scope: Scope::Build {
            key: "key",
            generation: 1,
        },
    }
    .built(
        ids.iter()
            .cloned()
            .map(|id| (id, "fixture:1".into()))
            .collect(),
    );
    let db = Connection::open(runner.root.join("image-uses.sqlite")).unwrap();
    db.execute("UPDATE image_uses SET first_ms=1, last_ms=1", [])
        .unwrap();
    let stop = AtomicBool::new(false);
    let now = wrq_core::UnixMillis::from_millis(48 * 60 * 60 * 1000);
    runner.prune_image_uses(now, &stop, |_| true).unwrap();
    db.execute("UPDATE image_use_prune_cursor SET after_row=1", [])
        .unwrap();
    runner
        .prune_image_uses(now, &stop, |id| {
            assert_eq!(id, ids[1]);
            // The callback runs after the write transaction has started and selected its rows.
            stop.store(true, Ordering::Relaxed);
            false
        })
        .unwrap();
    assert!(stop.load(Ordering::Relaxed));
    let count = db
        .query_row("SELECT count(*) FROM image_uses", [], |row| {
            row.get::<_, u32>(0)
        })
        .unwrap();
    let cursor = db
        .query_row("SELECT after_row FROM image_use_prune_cursor", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(
        (count, cursor),
        (2, 1),
        "cancellation must preserve both rows and cursor"
    );
}

#[test]
fn image_use_pruning_preserves_signed_legacy_rows_until_the_first_cutoff() {
    use std::sync::atomic::AtomicBool;
    use wrq_core::UnixMillis;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        Runner::open(root.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    UseSite {
        root: &runner.root,
        project: "project",
        job: "job",
        scope: Scope::Attempt("job"),
    }
    .built(vec![(format!("sha256:{:064x}", 1), "fixture:1".into())]);
    let db = Connection::open(runner.root.join("image-uses.sqlite")).unwrap();
    db.execute("UPDATE image_uses SET first_ms=-1, last_ms=-1", [])
        .unwrap();
    let count = || {
        db.query_row("SELECT count(*) FROM image_uses", [], |row| {
            row.get::<_, u32>(0)
        })
        .unwrap()
    };

    let stop = AtomicBool::new(false);
    let first_cutoff = 24 * 60 * 60 * 1000;
    runner
        .prune_image_uses(UnixMillis::from_millis(first_cutoff - 1), &stop, |_| false)
        .unwrap();
    assert_eq!(count(), 1);
    runner
        .prune_image_uses(UnixMillis::from_millis(first_cutoff), &stop, |_| false)
        .unwrap();
    assert_eq!(count(), 0);
}

#[test]
fn image_use_recording_will_not_read_recipes_outside_the_job_tree() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = root.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let outside = root.path().join("outside");
    fs::write(&outside, "FROM unrelated:latest\n").unwrap();
    std::os::unix::fs::symlink(outside, tree.join("Dockerfile")).unwrap();
    assert!(recipe(&tree, &tree.join("Dockerfile")).is_none());
}

#[test]
fn image_use_recording_failure_does_not_block_the_build() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(root.path().join("image-uses.sqlite")).unwrap();
    let site = UseSite {
        root: root.path(),
        project: "project",
        job: "job",
        scope: Scope::Attempt("job"),
    };
    site.built(vec![(
        format!("sha256:{}", "0".repeat(64)),
        "built:1".into(),
    )]);
}
