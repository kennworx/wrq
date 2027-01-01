#![allow(clippy::unwrap_used, reason = "test fixture failures should panic")]

use super::*;
use crate::engine::container_engine::ContainerEngine as _;
use crate::MockEngine;

#[test]
fn queued_image_intake_ignores_a_legacy_marker_removed_after_listing() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let claims = Claims::new(root.path(), "runner");
    let marker = claims
        .sweep_marker(&format!("sha256:{}", "a".repeat(64)))
        .unwrap();
    claims.reserve_sweep_batch([marker.as_path()]).unwrap();
    let entry = fs::read_dir(root.path()).unwrap().next().unwrap().unwrap();
    assert_eq!(entry.path(), marker);
    fs::remove_file(marker).unwrap();
    assert!(!queue_marker_has_content(&entry).unwrap());
}

#[test]
fn claims_survive_reopen_and_release_only_the_exact_token_and_phase() {
    let root = tempfile::tempdir().unwrap();
    let store = Claims::new(root.path(), "runner");
    let ids = || {
        Ok(BTreeMap::from([(
            "key".into(),
            format!("sha256:{}", "a".repeat(64)),
        )]))
    };
    let old = store.ready("job", ids).unwrap();
    let token = store.ready("job", ids).unwrap();
    assert_ne!(old, token);
    assert!(!store.begin("job", &old, ids).unwrap());
    assert!(!store.release("job", &old, ClaimPhase::Ready).unwrap());
    assert!(!store.begin("other", &token, ids).unwrap());
    assert!(!store.begin("job", &token, || Ok(BTreeMap::new())).unwrap());
    assert!(store.begin("job", &token, ids).unwrap());
    let reopened = Claims::new(root.path(), "runner");
    assert_eq!(
        reopened.snapshot().unwrap().claims["job"].phase,
        ClaimPhase::Starting
    );
    assert_eq!(
        reopened.ready("job", ids).unwrap_err().to_string(),
        "image claim already handed to a start"
    );
    assert!(!reopened.release("job", &token, ClaimPhase::Ready).unwrap());
    assert!(reopened
        .release("job", &token, ClaimPhase::Starting)
        .unwrap());
    assert!(!reopened
        .release("job", &token, ClaimPhase::Starting)
        .unwrap());
    assert_eq!(
        store.snapshot().unwrap().claims["job"].phase,
        ClaimPhase::Released
    );
}

#[test]
fn released_claims_are_compacted_without_reusing_tokens() {
    let root = tempfile::tempdir().unwrap();
    let store = Claims::new(root.path(), "runner");
    let ids = || {
        Ok(BTreeMap::from([(
            "key".into(),
            format!("sha256:{}", "a".repeat(64)),
        )]))
    };
    store.ready("queued", ids).unwrap();
    let starting = store.ready("starting", ids).unwrap();
    assert!(store.begin("starting", &starting, ids).unwrap());
    let old = store.ready("first", ids).unwrap();
    assert!(store.release("first", &old, ClaimPhase::Ready).unwrap());
    let latest = store.ready("second", ids).unwrap();
    assert!(store.release("second", &latest, ClaimPhase::Ready).unwrap());

    let reopened = Claims::new(root.path(), "runner");
    let snapshot = reopened.snapshot().unwrap();
    assert!(!snapshot.claims.contains_key("first"));
    assert_eq!(snapshot.claims["second"].phase, ClaimPhase::Released);
    assert!(snapshot.claims["second"].images.is_empty());
    assert_eq!(snapshot.claims["queued"].phase, ClaimPhase::Ready);
    assert_eq!(snapshot.claims["starting"].phase, ClaimPhase::Starting);
    assert_eq!(snapshot.number, latest.number);
    let fresh = reopened.ready("first", ids).unwrap();
    assert!(fresh.number > snapshot.number);
    assert!(!reopened.release("first", &old, ClaimPhase::Ready).unwrap());
}

#[test]
fn claim_coverage_retires_only_omitted_ready_claims_it_covers() {
    let root = tempfile::tempdir().unwrap();
    let store = Claims::new(root.path(), "runner");
    let ids = || {
        Ok(BTreeMap::from([(
            "key".into(),
            format!("sha256:{}", "a".repeat(64)),
        )]))
    };
    let dropped = store.ready("dropped", ids).unwrap();
    let kept = store.ready("kept", ids).unwrap();
    let starting = store.ready("starting", ids).unwrap();
    assert!(store.begin("starting", &starting, ids).unwrap());
    let coverage = store.coverage().unwrap();
    let later = store.ready("later", ids).unwrap();
    let retained = BTreeMap::from([("kept".into(), kept.clone())]);
    let foreign = ClaimToken {
        instance: "other".into(),
        number: coverage.number,
    };
    assert_eq!(store.reconcile(&foreign, &retained).unwrap(), 0);
    assert_eq!(store.reconcile(&coverage, &retained).unwrap(), 1);
    assert!(!store.begin("dropped", &dropped, ids).unwrap());
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.claims["kept"].token, kept);
    assert_eq!(snapshot.claims["later"].token, later);
    assert_eq!(snapshot.claims["starting"].phase, ClaimPhase::Starting);
    assert_eq!(store.reconcile(&coverage, &retained).unwrap(), 0);
    store.retire_ready_on_open().unwrap();
    assert_eq!(store.snapshot().unwrap().claims.len(), 1);
    assert_eq!(store.snapshot().unwrap().claims["starting"].token, starting);
    assert!(!store.begin("later", &later, ids).unwrap());
}

#[test]
fn sweep_reservation_does_not_hold_the_lock_during_delete() {
    let root = tempfile::tempdir().unwrap();
    let store = Claims::new(root.path(), "runner");
    let id = format!("sha256:{}", "a".repeat(64));
    let other = format!("sha256:{}", "b".repeat(64));
    store
        .sweep_unclaimed(&id, || {
            // Avoid blocking forever when testing the old implementation.
            store
                .open_lock()?
                .try_lock()
                .expect("delete must not hold the claim lock");
            assert!(store
                .ready("same", || Ok([("key".into(), id.clone())].into()))
                .is_err());
            let token = store.ready("other", || Ok([("key".into(), other)].into()))?;
            assert!(store.release("other", &token, ClaimPhase::Ready)?);
            Ok(())
        })
        .unwrap();
}

#[test]
fn unreadable_claim_snapshot_does_not_allow_removal() {
    let root = tempfile::tempdir().unwrap();
    let store = Claims::new(root.path(), "runner");
    // Reading a directory as a file fails even when the test runs as root.
    fs::create_dir(root.path().join("image-claims.sqlite")).unwrap();
    let error = store
        .remove_if_enabled("image-id", true, || {
            panic!("unreadable claims allowed removal")
        })
        .unwrap_err();
    assert!(matches!(error, Error::Io(_)));
}

#[test]
fn a_missing_image_row_cannot_authorize_sweep() {
    let root = tempfile::tempdir().unwrap();
    let store = Claims::new(root.path(), "runner");
    let id = format!("sha256:{}", "a".repeat(64));
    store
        .ready("job", || Ok([("key".into(), id.clone())].into()))
        .unwrap();
    rusqlite::Connection::open(root.path().join("image-claims.sqlite"))
        .unwrap()
        .execute("DELETE FROM claimed_image", [])
        .unwrap();
    assert!(store
        .remove_if_enabled(&id, true, || panic!("lost protected image"))
        .is_err());
}

#[test]
fn fake_docker_image_claim_orders_inspection_start_and_removal() {
    let engine = MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner =
        crate::Runner::open(root.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let store = runner.image_claims();
    let built_id = engine.image("localhost/fixture:built", root.path());
    let inspect = || {
        let val = engine
            .inspect_image("localhost/fixture:built", std::time::Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let id = val["Id"].as_str().unwrap().to_owned();
        Ok(BTreeMap::from([("key".into(), id)]))
    };
    let id = inspect().unwrap().into_values().next().unwrap();
    assert_eq!(id, built_id);
    assert_eq!(
        store
            .remove(&id, || panic!("disabled removal ran"))
            .unwrap(),
        Removal::NotYet
    );
    let a = store
        .ready("a", || {
            assert!(matches!(
                store.open_lock()?.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            inspect()
        })
        .unwrap();
    let b = store.ready("b", inspect).unwrap();
    assert_eq!(
        store
            .remove_if_enabled(&id, true, || panic!("queued claim lost"))
            .unwrap(),
        Removal::Claimed
    );
    assert!(store
        .begin("a", &a, || {
            // A second handle cannot reserve removal during inspect-before-create.
            assert!(matches!(
                store.open_lock()?.try_lock(),
                Err(std::fs::TryLockError::WouldBlock)
            ));
            inspect()
        })
        .unwrap());
    assert!(store.release("b", &b, ClaimPhase::Ready).unwrap());
    assert_eq!(
        store
            .remove_if_enabled(&id, true, || panic!("starting claim lost"))
            .unwrap(),
        Removal::Claimed
    );
    assert!(store.release("a", &a, ClaimPhase::Starting).unwrap());
    assert_eq!(
        store
            .remove_if_enabled(&id, true, || {
                assert!(matches!(
                    store.open_lock()?.try_lock(),
                    Err(std::fs::TryLockError::WouldBlock)
                ));
                assert!(engine
                    .delete_image(&id, std::time::Duration::from_secs(1))
                    .unwrap());
                Ok(())
            })
            .unwrap(),
        Removal::Removed
    );
}
