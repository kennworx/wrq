#[test]
fn image_sweep_releases_a_reservation_acquired_after_the_pass_deadline() {
    let f = Fixture::new();
    let id = f.dangling_job("job:old");
    let image = crate::docker::inspect_images(std::slice::from_ref(&id))
        .unwrap()
        .remove(0);
    let before_calls = f.fake.calls();
    let mut after = String::new();
    let mut pass = super::progress::Pass::new(
        &mut after,
        std::time::Instant::now() - std::time::Duration::from_secs(10),
    );
    // Bypass the pre-reservation check: storage consumed the rest of the window.
    let reason = f
        .runner
        .remove_for_sweep(
            &image,
            None,
            None,
            &Arc::default(),
            &mut pass,
            &mut wrq_core::ImageReport::default(),
        )
        .unwrap();
    assert_eq!(reason, Some("scheduled sweep removal limit"));
    assert!(after.is_empty());
    assert_eq!(f.fake.calls(), before_calls);
    f.runner
        .image_claims()
        .ensure_not_sweep_reserved(&id)
        .unwrap();
    f.docker(&["image", "rm", &id]);
}

#[test]
fn image_sweep_releases_the_fence_after_explicit_moby_container_conflicts() {
    let f = Fixture::new();
    let running = f.dangling_job("job:running");
    let stopped = f.dangling_job("job:stopped");
    let running_clone = running.clone();
    let stopped_clone = stopped.clone();
    f.fake.on_call(move |_, op| {
        if op == format!("delete_image {running_clone}") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: conflict: unable to delete abc (cannot be forced) - image is being used by running container def",
            )));
        }
        if op == format!("delete_image {stopped_clone}") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: conflict: unable to delete abc (must be forced) - image is being used by stopped container def",
            )));
        }
        None
    });
    f.runner.sweep_images(NOW, &Arc::default()).unwrap();
    f.fake.clear_hook();
    let report = f.runner.image_report().unwrap();
    assert_eq!(report.kept.get("removal refused by the engine"), Some(&2));
    let claims = f.runner.image_claims();
    for id in [&running, &stopped] {
        claims.ensure_not_sweep_reserved(id).unwrap();
        f.docker(&["image", "rm", id]);
    }
}

#[test]
fn image_sweep_lost_removal_reply_blocks_claim_after_runner_reopen() {
    let f = Fixture::new();
    let id = f.dangling_job("old:prepared");
    let other = f.image("new:prepared", "job", "7000000");
    let id_clone = id.clone();
    f.fake.on_call(move |_, op| {
        if op == format!("delete_image {id_clone}") {
            return Some(Err(std::io::Error::other(
                "connection reset after delete dispatch",
            )));
        }
        None
    });
    f.runner
        .sweep_images(NOW, &Arc::new(AtomicBool::new(false)))
        .unwrap();
    f.fake.clear_hook();
    assert!(f.exists(&id), "engine has not finished the delete");
    let preview = f
        .runner
        .preview_job_images(
            NOW,
            None,
            &Arc::new(AtomicBool::new(false)),
            f.runner.configured_sweep_ages(),
        )
        .unwrap();
    assert_eq!(preview.would_remove, 0);
    assert!(preview.text.contains("1: claimed or reserved"));
    let reopened = Runner::open(f.dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let claims = reopened.image_claims();
    assert!(claims.sweep_candidates(&["../invalid".into()]).is_err());
    assert!(claims
        .ready("old", || Ok([("old".into(), id.clone())].into()))
        .is_err());
    assert!(claims
        .ready("other", || Ok([("other".into(), other.clone())].into()))
        .is_ok());
    claims
        .sweep_unclaimed(&id, || panic!("retried an unsettled delete"))
        .unwrap();
    assert!(claims
        .sweep_unclaimed("../invalid", || panic!("deleted a noncanonical ID"))
        .is_err());
    f.docker(&["image", "rm", &id]);
    f.docker(&["image", "rm", &other]);
}

// r[verify cluster.image-sweep]
#[test]
fn remote_sweep_keys_fail_closed_when_absent_unresolved_or_stale() {
    use std::{
        collections::BTreeSet,
        time::{Duration, Instant},
    };
    let f = Fixture::new();
    let max_age = Duration::from_secs(60);
    let now = Instant::now();
    // Before the coordinator sends runner-info, keys are None (fail closed).
    assert_eq!(
        *f.runner.remote_sweep_keys_at(now, max_age).lock().unwrap(),
        None
    );

    let keys: BTreeSet<String> = ["key-a".into()].into();
    f.runner.note_remote_sweep_keys_at(Some(keys.clone()), now);
    assert_eq!(
        *f.runner
            .remote_sweep_keys_at(now + max_age, max_age)
            .lock()
            .unwrap(),
        Some(keys)
    );
    // Past max_age, keys clear back to None (fail closed).
    assert_eq!(
        *f.runner
            .remote_sweep_keys_at(now + max_age + Duration::from_millis(1), max_age)
            .lock()
            .unwrap(),
        None
    );

    // Unresolved coordinator snapshot (None) also fails closed immediately.
    f.runner
        .note_remote_sweep_keys_at(Some(["key-b".into()].into()), now);
    f.runner.note_remote_sweep_keys_at(None, now);
    assert_eq!(
        *f.runner.remote_sweep_keys_at(now, max_age).lock().unwrap(),
        None
    );
}
