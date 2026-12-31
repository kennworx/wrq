use crate::{
    docker::Local,
    image_inventory::{inventory_with, qualifies, Verdict},
};
use std::{collections::BTreeSet, time::Duration};
use wrq_core::UnixMillis;

fn utc(ms: u64) -> UnixMillis {
    UnixMillis::from_millis(ms)
}

fn candidate() -> crate::docker::ImageInfo {
    crate::docker::ImageInfo {
        id: "sha256:one".into(),
        size: 0,
        created: Some("1970-01-01T00:00:01Z".into()),
        repo_tags: vec!["wrq-old:latest".into()],
        repo_digests: vec![],
        labels: std::collections::BTreeMap::default(),
    }
}

#[test]
fn an_image_that_became_used_between_the_list_and_the_removal_is_skipped() {
    use crate::docker::Docker;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("wrq-old:latest", dir.path());
    let id = Local
        .list_images()
        .unwrap()
        .into_iter()
        .find(|image| image.repo_tags.contains(&"wrq-old:latest".into()))
        .unwrap()
        .id;
    let container = fake.docker(&["create", "wrq-old:latest"]);
    assert_eq!(container.code, 0);
    let lock = std::sync::RwLock::new(());
    let report = crate::image_inventory::adopt_unlabelled_with(
        &Local,
        &[id],
        utc(u64::MAX),
        Duration::ZERO,
        false,
        &lock,
        &[],
    )
    .unwrap();
    assert_eq!(report.removed.len(), 0);
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert_eq!(fake.docker(&["rm", container.text().trim()]).code, 0);
}

#[test]
fn one_failing_removal_does_not_stop_the_rest() {
    use crate::docker::Docker;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("wrq-failing:latest", dir.path());
    fake.image("wrq-other:latest", dir.path());
    let images = Local.list_images().unwrap();
    let id = |tag: &str| {
        images
            .iter()
            .find(|image| image.repo_tags.iter().any(|t| t == tag))
            .unwrap()
            .id
            .clone()
    };
    assert_eq!(
        fake.docker(&["tag", "wrq-failing:latest", "wrq-alias:latest"])
            .code,
        0
    );
    let ids = [id("wrq-failing:latest"), id("wrq-other:latest")];
    let report = crate::image_inventory::adopt_unlabelled_with(
        &Local,
        &ids,
        utc(u64::MAX),
        Duration::ZERO,
        false,
        &std::sync::RwLock::new(()),
        &[],
    )
    .unwrap();
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.removed, [ids[1].clone()]);
}

#[test]
fn the_removal_takes_the_admission_lock() {
    use crate::docker::Docker;
    use std::{
        sync::{mpsc, Arc, RwLock},
        time::Duration,
    };
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("wrq-locked:latest", dir.path());
    let id = Local
        .list_images()
        .unwrap()
        .into_iter()
        .find(|image| image.repo_tags.contains(&"wrq-locked:latest".into()))
        .unwrap()
        .id;
    let lock = Arc::new(RwLock::new(()));
    let guard = lock.read().unwrap();
    let other = Arc::clone(&lock);
    let (send, recv) = mpsc::channel();
    let task = std::thread::spawn(move || {
        send.send(()).unwrap();
        crate::image_inventory::adopt_unlabelled_with(
            &Local,
            &[id],
            utc(u64::MAX),
            Duration::ZERO,
            false,
            &other,
            &[],
        )
        .unwrap()
    });
    recv.recv().unwrap();
    assert!(!task.is_finished());
    crate::clock::sleep_blocking(Duration::from_millis(30));
    assert!(fake.calls().iter().all(|call| !call.contains("image rm")));
    drop(guard);
    assert_eq!(task.join().unwrap().removed.len(), 1);
}

#[test]
fn a_dangling_image_is_removed_only_with_the_flag_and_docker_dangling() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("parent:tag", dir.path());
    let container = fake.docker(&["create", "parent:tag"]);
    assert_eq!(container.code, 0);
    let child = fake.docker(&["commit", container.text().trim()]);
    assert_eq!(child.code, 0);
    let child_id = child.text().trim().to_owned();
    assert_eq!(fake.docker(&["rm", container.text().trim()]).code, 0);
    let parent_id = fake.untagged_image("parent:tag", &[]);
    let lock = std::sync::RwLock::new(());
    let ids = [parent_id.clone(), child_id.clone()];
    let preview = crate::image_inventory::adopt_unlabelled_with(
        &Local,
        &ids,
        utc(u64::MAX),
        Duration::ZERO,
        false,
        &lock,
        &[],
    )
    .unwrap();
    assert_eq!(preview.skipped.len(), 2, "{preview:?}");
    let report = crate::image_inventory::adopt_unlabelled_with(
        &Local,
        &ids,
        utc(u64::MAX),
        Duration::ZERO,
        true,
        &lock,
        &[],
    )
    .unwrap();
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    assert_eq!(report.removed, [child_id]);
    assert_eq!(fake.docker(&["image", "rm", &parent_id]).code, 0);
}

#[test]
fn a_fresh_listing_failure_preserves_earlier_removals_and_reports_later_candidates() {
    for fail_used in [true, false] {
        let mut docker = crate::retention_tests::Fake::empty();
        for id in ["one", "two", "three"] {
            let mut image = candidate();
            image.id = id.into();
            docker.images.borrow_mut().push(image);
        }
        docker.fail_used_after_removal = fail_used;
        docker.fail_dangling_after_removal = !fail_used;
        let ids = ["one".into(), "two".into(), "three".into()];
        let report = crate::image_inventory::adopt_unlabelled_with(
            &docker,
            &ids,
            utc(100_000),
            Duration::ZERO,
            false,
            &std::sync::RwLock::new(()),
            &[],
        )
        .unwrap();
        assert_eq!(report.removed, ["one"]);
        assert_eq!(report.failed.len(), 2);
        assert_eq!(report.failed[0].0, "two");
        assert_eq!(report.failed[1].0, "three");
    }
}

#[test]
fn an_image_that_vanishes_during_removal_is_reported_as_skipped() {
    let mut docker = crate::retention_tests::Fake::empty();
    docker.images.borrow_mut().push(candidate());
    docker.vanished_image = Some("sha256:one".into());
    let report = crate::image_inventory::adopt_unlabelled_with(
        &docker,
        &["sha256:one".into()],
        utc(100_000),
        Duration::ZERO,
        false,
        &std::sync::RwLock::new(()),
        &[],
    )
    .unwrap();
    assert_eq!(report.skipped, [("sha256:one".into(), "not found".into())]);
}

#[test]
fn the_public_operation_reports_a_missing_image_and_removes_an_eligible_one() {
    use crate::docker::Docker;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("wrq-public:latest", dir.path());
    let image = Local
        .list_images()
        .unwrap()
        .into_iter()
        .find(|image| image.repo_tags.contains(&"wrq-public:latest".into()))
        .unwrap();
    let report = crate::adopt_unlabelled(
        &["sha256:missing".into(), image.id.clone()],
        u64::MAX,
        0,
        false,
        &std::sync::RwLock::new(()),
        &[],
    )
    .unwrap();
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.removed, [image.id]);
}

#[test]
fn unlabelled_cleanup_keeps_configured_images_even_after_preview() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let tag = "localhost/wrq-custom:latest";
    fake.image(tag, dir.path());
    let id = fake
        .docker(&["image", "inspect", "--format", "{{.Id}}", tag])
        .text()
        .trim()
        .to_owned();
    let report = crate::adopt_unlabelled(
        std::slice::from_ref(&id),
        u64::MAX,
        0,
        false,
        &std::sync::RwLock::new(()),
        &["wrq-custom".into()],
    )
    .unwrap();
    assert_eq!(report.skipped, [(id, "configured image".into())]);
    assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
}

#[test]
fn a_matching_unused_old_unlabelled_image_qualifies() {
    assert_eq!(
        qualifies(
            &candidate(),
            utc(100_000),
            Duration::from_secs(20),
            false,
            &BTreeSet::new(),
            &BTreeSet::new()
        ),
        Verdict::Remove
    );
}

#[test]
fn a_name_outside_the_patterns_never_qualifies() {
    let mut image = candidate();
    image.repo_tags = vec!["tenant:latest".into()];
    assert_eq!(
        qualifies(
            &image,
            utc(100_000),
            Duration::from_secs(20),
            false,
            &BTreeSet::new(),
            &BTreeSet::new()
        ),
        Verdict::Skip(crate::image_inventory::Reason::NotMatching)
    );
}

#[test]
fn a_labelled_image_never_qualifies() {
    let mut image = candidate();
    image.labels.insert("wrq.managed".into(), "false".into());
    assert_eq!(
        qualifies(
            &image,
            utc(100_000),
            Duration::from_secs(20),
            false,
            &BTreeSet::new(),
            &BTreeSet::new()
        ),
        Verdict::Skip(crate::image_inventory::Reason::Labelled)
    );
}

#[test]
fn a_used_image_never_qualifies() {
    let image = candidate();
    let used = [image.id.clone()].into();
    assert_eq!(
        qualifies(
            &image,
            utc(100_000),
            Duration::from_secs(20),
            false,
            &used,
            &BTreeSet::new()
        ),
        Verdict::Skip(crate::image_inventory::Reason::InUse)
    );
}

#[test]
fn a_young_image_never_qualifies() {
    let image = candidate();
    for now in [0, 1_000, 20_999] {
        assert_eq!(
            qualifies(
                &image,
                utc(now),
                Duration::from_secs(20),
                false,
                &BTreeSet::new(),
                &BTreeSet::new()
            ),
            Verdict::Skip(crate::image_inventory::Reason::TooYoung)
        );
    }
    let mut unknown = image;
    unknown.created = None;
    assert_eq!(
        qualifies(
            &unknown,
            utc(100_000),
            Duration::from_secs(20),
            false,
            &BTreeSet::new(),
            &BTreeSet::new()
        ),
        Verdict::Skip(crate::image_inventory::Reason::TooYoung)
    );
}

#[test]
fn inventory_snapshot_preserves_future_unknown_and_exact_age_edges() {
    let docker = crate::retention_tests::Fake::empty();
    for (id, created) in [
        ("future", "1970-01-01T00:00:02.001Z"),
        ("pre-epoch", "1969-12-31T23:59:59.999Z"),
        ("old", "1970-01-01T00:00:01Z"),
    ] {
        let mut image = candidate();
        image.id = id.into();
        image.repo_tags = vec![format!("wrq-{id}:latest")];
        image.created = Some(created.into());
        docker.images.borrow_mut().push(image);
    }
    let inventory = crate::image_inventory::inventory_structured_with(&docker, utc(2_000)).unwrap();
    let ages: std::collections::BTreeMap<_, _> = inventory
        .images()
        .into_iter()
        .map(|image| (image.id, image.age_ms))
        .collect();
    assert_eq!(ages["future"], None);
    assert_eq!(ages["pre-epoch"], None);
    assert_eq!(ages["old"], Some(1_000));
    let preview = inventory.preview(1, false);
    assert_eq!(preview.images.len(), 1);
    assert_eq!(preview.images[0].id, "old");
    let rendered = inventory.render(1, false);
    assert!(rendered.contains("wrq-future:latest age=0s"));
    assert!(rendered.contains("wrq-pre-epoch:latest age=unknown"));
}

#[test]
fn an_untagged_image_qualifies_only_with_the_flag_and_docker_dangling() {
    let mut image = candidate();
    image.repo_tags.clear();
    let dangling = [image.id.clone()].into();
    for (flag, ids) in [(false, &dangling), (true, &BTreeSet::new())] {
        assert_eq!(
            qualifies(
                &image,
                utc(100_000),
                Duration::from_secs(20),
                flag,
                &BTreeSet::new(),
                ids
            ),
            Verdict::Skip(crate::image_inventory::Reason::NotDangling)
        );
    }
    assert_eq!(
        qualifies(
            &image,
            utc(100_000),
            Duration::from_secs(20),
            true,
            &BTreeSet::new(),
            &dangling
        ),
        Verdict::Remove
    );
}

#[test]
fn an_untagged_parent_is_not_removed_even_with_the_flag() {
    let mut image = candidate();
    image.repo_tags.clear();
    assert_eq!(
        qualifies(
            &image,
            utc(100_000),
            Duration::from_secs(20),
            true,
            &BTreeSet::new(),
            &BTreeSet::new()
        ),
        Verdict::Skip(crate::image_inventory::Reason::NotDangling)
    );
    image.repo_digests.push("example/image@sha256:abc".into());
    let dangling = [image.id.clone()].into();
    assert_eq!(
        qualifies(
            &image,
            utc(100_000),
            Duration::from_secs(20),
            true,
            &BTreeSet::new(),
            &dangling
        ),
        Verdict::Skip(crate::image_inventory::Reason::NotDangling)
    );
}

#[test]
fn the_dry_run_lists_unlabelled_wrq_looking_images_with_their_age() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("wrq-old:latest", dir.path());
    fake.image("localhost/wrq-other:latest", dir.path());
    use crate::docker::Docker;
    let images = Local.list_images().unwrap();
    let created = images
        .iter()
        .find(|image| image.repo_tags.iter().any(|tag| tag == "wrq-old:latest"))
        .unwrap()
        .created
        .as_deref()
        .unwrap();
    let now = u64::try_from(
        chrono::DateTime::parse_from_rfc3339(created)
            .unwrap()
            .timestamp_millis(),
    )
    .unwrap()
        + 90_000;
    let output = inventory_with(&Local, utc(now)).unwrap();
    assert!(
        output.contains("unlabelled wrq-old:latest age=90s"),
        "{output}"
    );
    assert!(
        output.contains("unlabelled localhost/wrq-other:latest"),
        "{output}"
    );
    assert!(output.contains("age="), "{output}");
    assert!(!output.contains("eligible"), "{output}");
    let old_output = inventory_with(&Local, utc(now + 86_400_000)).unwrap();
    assert!(old_output.contains("age=86490s eligible"), "{old_output}");
    assert!(output.contains("removal needs --adopt-unlabelled --yes"));
}

#[test]
fn the_dry_run_lists_dangling_images() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("base:tag", dir.path());
    let container = fake.docker(&["create", "base:tag"]);
    assert_eq!(container.code, 0);
    let id = String::from_utf8(container.stdout)
        .unwrap()
        .trim()
        .to_owned();
    let image = fake.docker(&["commit", &id]);
    assert_eq!(image.code, 0);
    let image_id = String::from_utf8(image.stdout).unwrap().trim().to_owned();
    assert_eq!(fake.docker(&["rm", &id]).code, 0);
    let output = inventory_with(&Local, utc(u64::MAX)).unwrap();
    assert!(output.contains("dangling"), "{output}");
    assert!(output.contains("size="), "{output}");
    assert!(output.contains("age="), "{output}");
    assert_eq!(fake.docker(&["image", "rm", &image_id]).code, 0);
}

#[test]
fn untagged_parent_and_digest_only_images_are_not_dangling() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("parent:tag", dir.path());
    fake.image("digest:tag", dir.path());
    let container = fake.docker(&["create", "parent:tag"]);
    assert_eq!(container.code, 0);
    let container_id = container.text().trim().to_owned();
    let child = fake.docker(&["commit", &container_id]);
    assert_eq!(child.code, 0);
    let child_id = child.text().trim().to_owned();
    assert_eq!(fake.docker(&["rm", &container_id]).code, 0);
    let parent_id = fake.untagged_image("parent:tag", &[]);
    let digest_id = fake.untagged_image("digest:tag", &["example/image@sha256:abcd"]);
    let output = inventory_with(&Local, utc(u64::MAX)).unwrap();
    assert!(!output.contains(&parent_id), "{output}");
    assert!(!output.contains(&digest_id), "{output}");
    assert!(output.contains(&child_id), "{output}");
    assert_eq!(fake.docker(&["image", "rm", &child_id]).code, 0);
}

#[test]
fn an_image_that_does_not_match_the_patterns_is_never_listed() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("tenant:latest", dir.path());
    fake.image("registry.example/tenant/wrq-old:latest", dir.path());
    fake.image("demo-ci-123-456-job:latest", dir.path());
    fake.image_with_labels(
        "wrq-labelled:latest",
        dir.path(),
        [("wrq.managed".into(), "false".into())].into(),
    );
    let output = inventory_with(&Local, utc(u64::MAX)).unwrap();
    assert!(!output.contains("tenant:latest"), "{output}");
    assert!(
        !output.contains("registry.example/tenant/wrq-old:latest"),
        "{output}"
    );
    assert!(!output.contains("demo-ci-123-456-job:latest"), "{output}");
    assert!(!output.contains("wrq-labelled:latest"), "{output}");
}

#[test]
fn missing_creation_time_is_reported_as_unknown() {
    let daemon = crate::retention_tests::Fake::empty();
    daemon.images.borrow_mut().push(crate::docker::ImageInfo {
        id: "one".into(),
        size: 12,
        created: None,
        repo_tags: vec!["wrq-old:latest".into()],
        repo_digests: Vec::new(),
        labels: Default::default(),
    });
    let output = inventory_with(&daemon, utc(100_000)).unwrap();
    assert!(output.contains("age=unknown"), "{output}");
}

#[test]
fn the_inventory_never_removes_anything() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    fake.image("wrq-old:latest", dir.path());
    inventory_with(&Local, utc(u64::MAX)).unwrap();
    assert_eq!(fake.docker(&["image", "inspect", "wrq-old:latest"]).code, 0);
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
}
