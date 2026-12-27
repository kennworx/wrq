use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::{Eligibility, ImageInfo, ImagePrunePlan, ImagePruneReason};

fn plan_image_prune(
    images: &[ImageInfo],
    needed: &BTreeMap<String, BTreeSet<String>>,
    current: &str,
    previous: Option<&str>,
    count: usize,
    in_use: &HashSet<String>,
    protected: &[String],
) -> ImagePrunePlan {
    let mut keep = BTreeSet::from([current.to_owned()]);
    if count > 1 {
        if let Some(previous) = previous {
            keep.insert(previous.to_owned());
        }
    }
    let eligibility = Eligibility {
        recorded_versions: records(images),
        keep,
    };
    crate::plan_image_prune(
        images,
        needed,
        current,
        previous,
        count,
        in_use,
        protected,
        &eligibility,
    )
}

fn records(images: &[ImageInfo]) -> BTreeMap<String, BTreeSet<String>> {
    let mut records: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for image in images {
        if let Some(version) = &image.version {
            records
                .entry(version.clone())
                .or_default()
                .insert(image.id.clone());
        }
    }
    records
}

fn image(id: &str, version: Option<&str>, managed: bool, tags: &[&str]) -> ImageInfo {
    ImageInfo {
        id: id.into(),
        managed,
        component: "tla-image".into(),
        version: version.map(str::to_owned),
        content: None,
        tags: tags.iter().map(|s| (*s).to_owned()).collect(),
    }
}

#[test]
fn a_labelled_image_absent_from_its_version_record_is_never_a_candidate() {
    let images = [image(
        "unrecorded",
        Some("1.0.0"),
        true,
        &["wrq-tla:unrecorded"],
    )];
    let eligibility = Eligibility {
        recorded_versions: BTreeMap::from([("1.0.0".into(), BTreeSet::from(["different".into()]))]),
        keep: ["2.0.0".into()].into(),
    };
    let recorded = BTreeMap::from([("1.0.0".into(), BTreeSet::from(["different".into()]))]);
    let plan = crate::plan_image_prune(
        &images,
        &recorded,
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &eligibility,
    );
    assert_eq!(plan.remove, []);
    assert_eq!(
        plan.keep,
        [(
            "wrq-tla:unrecorded".into(),
            ImagePruneReason::UnrecordedIdentity
        )]
    );
}

#[test]
fn an_old_recorded_version_image_not_needed_by_a_kept_version_is_a_candidate() {
    let images = [image("old", Some("1.0.0"), true, &["wrq-tla:old"])];
    let eligibility = Eligibility {
        recorded_versions: records(&images),
        keep: ["2.0.0".into()].into(),
    };
    let plan = crate::plan_image_prune(
        &images,
        &BTreeMap::new(),
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &eligibility,
    );
    assert_eq!(
        plan.remove,
        [("wrq-tla:old".into(), ImagePruneReason::NotNeeded)]
    );
}

#[test]
fn an_old_version_image_whose_id_a_kept_version_needs_is_protected() {
    let images = [image(
        "shared",
        Some("1.0.0"),
        true,
        &["wrq-tla:1.0.0", "wrq-tla:2.0.0"],
    )];
    let needed = BTreeMap::from([("2.0.0".into(), BTreeSet::from(["shared".into()]))]);
    let eligibility = Eligibility {
        recorded_versions: records(&images),
        keep: ["2.0.0".into()].into(),
    };
    let plan = crate::plan_image_prune(
        &images,
        &needed,
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &eligibility,
    );
    assert_eq!(plan.remove, []);
    assert_eq!(plan.keep.len(), 2);
}

#[test]
fn a_stale_tag_of_a_needed_id_is_not_removed_even_with_an_empty_keep_set() {
    let images = [image(
        "shared",
        Some("1.0.0"),
        true,
        &["wrq-tla:1.0.0", "wrq-tla:2.0.0"],
    )];
    let needed = BTreeMap::from([("2.0.0".into(), BTreeSet::from(["shared".into()]))]);
    let eligibility = Eligibility {
        recorded_versions: records(&images),
        keep: BTreeSet::new(),
    };
    let plan = crate::plan_image_prune(
        &images,
        &needed,
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &eligibility,
    );
    assert_eq!(plan.remove, []);
    assert_eq!(plan.keep.len(), 2);
}

#[test]
fn an_image_of_a_kept_version_is_never_a_candidate() {
    let images = [image("old", Some("1.0.0"), true, &["wrq-tla:old"])];
    let eligibility = Eligibility {
        recorded_versions: records(&images),
        keep: ["1.0.0".into()].into(),
    };
    let plan = crate::plan_image_prune(
        &images,
        &BTreeMap::new(),
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &eligibility,
    );
    assert_eq!(plan.remove, []);
    assert_eq!(
        plan.keep,
        [("wrq-tla:old".into(), ImagePruneReason::Needed)]
    );
}

#[test]
fn an_image_without_a_version_label_is_never_a_candidate() {
    let images = [image("legacy", None, true, &["wrq-tla:legacy"])];
    let plan = crate::plan_image_prune(
        &images,
        &BTreeMap::new(),
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &Eligibility::default(),
    );
    assert_eq!(plan.remove, []);
    assert_eq!(
        plan.keep,
        [("wrq-tla:legacy".into(), ImagePruneReason::Unversioned)]
    );
}

#[test]
fn an_image_of_a_version_without_a_record_is_never_a_candidate() {
    let images = [image("old", Some("1.0.0"), true, &["wrq-tla:old"])];
    let plan = crate::plan_image_prune(
        &images,
        &BTreeMap::new(),
        "2.0.0",
        None,
        1,
        &HashSet::new(),
        &[],
        &Eligibility::default(),
    );
    assert_eq!(plan.remove, []);
    assert_eq!(
        plan.keep,
        [("wrq-tla:old".into(), ImagePruneReason::NoRecord)]
    );
}

#[test]
fn version_switch_keeps_rollback_and_all_tags_on_shared_images() {
    let images = vec![
        image(
            "shared",
            Some("0.1.0-1"),
            true,
            &["wrq-tla:0.1.0-1", "wrq-tla:0.1.0-3", "wrq-tla:29"],
        ),
        image("previous", Some("0.1.0-2"), true, &["wrq-job:0.1.0-2"]),
        image("old", Some("0.1.0-1"), true, &["wrq-runner:0.1.0-1"]),
    ];
    let needed = BTreeMap::from([
        (
            "0.1.0-1".into(),
            BTreeSet::from(["shared".into(), "old".into()]),
        ),
        ("0.1.0-2".into(), BTreeSet::from(["previous".into()])),
        ("0.1.0-3".into(), BTreeSet::from(["shared".into()])),
    ]);
    let plan = plan_image_prune(
        &images,
        &needed,
        "0.1.0-3",
        Some("0.1.0-2"),
        2,
        &HashSet::new(),
        &[],
    );
    assert!(plan
        .keep
        .contains(&("wrq-tla:0.1.0-1".into(), ImagePruneReason::Needed)));
    assert!(plan
        .remove
        .contains(&("wrq-runner:0.1.0-1".into(), ImagePruneReason::NotNeeded)));
    assert!(plan
        .keep
        .contains(&("wrq-tla:0.1.0-3".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-tla:29".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-job:0.1.0-2".into(), ImagePruneReason::Needed)));
}

#[test]
fn retained_identity_keeps_stale_version_tags() {
    let mut shared = image(
        "shared",
        Some("0.1.0-1"),
        true,
        &[
            "wrq-job:0.1.0-1",
            "wrq-job:0.1.0-3",
            "wrq-job:2026.4.0-123",
            "wrq-job:current",
            "wrq-job:0.1.0-4",
            "wrq-job:0.1.0-abc",
        ],
    );
    shared.content = Some("2026.4.0-123".into());
    let needed = BTreeMap::from([("0.1.0-3".into(), BTreeSet::from(["shared".into()]))]);
    let plan = plan_image_prune(&[shared], &needed, "0.1.0-3", None, 2, &HashSet::new(), &[]);
    assert_eq!(plan.remove, []);
    assert!(plan
        .keep
        .contains(&("wrq-job:0.1.0-1".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-job:2026.4.0-123".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-job:current".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-job:0.1.0-4".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-job:0.1.0-abc".into(), ImagePruneReason::Needed)));
}

#[test]
fn unmanaged_in_use_protected_and_job_images_are_never_removed() {
    let images = vec![
        image("tenant", Some("0.1.0-1"), false, &["tenant:1"]),
        image("in-use", Some("0.1.0-1"), true, &["wrq-tla:old"]),
        image("protected", Some("0.1.0-1"), true, &["wrq-job:current"]),
        ImageInfo {
            component: "job".into(),
            ..image("job", Some("0.1.0-1"), true, &["wrq-job-built:latest"])
        },
        image("unversioned", None, true, &["wrq-tla:legacy"]),
    ];
    let plan = plan_image_prune(
        &images,
        &BTreeMap::new(),
        "0.1.0-3",
        Some("0.1.0-2"),
        2,
        &HashSet::from(["in-use".into()]),
        &["wrq-job:current".into()],
    );
    assert_eq!(plan.remove, Vec::new());
    for (tag, reason) in [
        ("tenant:1", ImagePruneReason::Unmanaged),
        ("wrq-tla:old", ImagePruneReason::InUse),
        ("wrq-job:current", ImagePruneReason::Protected),
        ("wrq-job-built:latest", ImagePruneReason::OutOfScope),
        ("wrq-tla:legacy", ImagePruneReason::Unversioned),
    ] {
        assert!(plan.keep.contains(&(tag.into(), reason)), "{tag}: {plan:?}");
    }
}

#[test]
fn needed_image_with_only_an_old_tag_keeps_it_until_retagged() {
    let images = vec![image("shared", Some("0.1.0-1"), true, &["wrq-tla:0.1.0-1"])];
    let needed = BTreeMap::from([
        ("0.1.0-1".into(), BTreeSet::from(["shared".into()])),
        ("0.1.0-2".into(), BTreeSet::from(["shared".into()])),
    ]);
    let plan = plan_image_prune(&images, &needed, "0.1.0-2", None, 1, &HashSet::new(), &[]);
    assert_eq!(plan.remove, Vec::new());
    assert_eq!(
        plan.keep,
        [("wrq-tla:0.1.0-1".into(), ImagePruneReason::Needed)]
    );
}

#[test]
fn keeps_dangling_needed_ids_and_versions_retained_by_label() {
    let images = vec![
        image("dangling", Some("0.1.0-2"), true, &[]),
        image("current", Some("0.1.0-3"), true, &["wrq-tla:current"]),
        image("old", Some("0.1.0-1"), true, &["wrq-tla:old"]),
    ];
    let needed = BTreeMap::from([("0.1.0-2".into(), BTreeSet::from(["dangling".into()]))]);
    let plan = plan_image_prune(&images, &needed, "0.1.0-3", None, 2, &HashSet::new(), &[]);
    assert!(plan
        .keep
        .contains(&("dangling".into(), ImagePruneReason::Needed)));
    assert!(plan
        .keep
        .contains(&("wrq-tla:current".into(), ImagePruneReason::Needed)));
    assert!(plan
        .remove
        .contains(&("wrq-tla:old".into(), ImagePruneReason::NotNeeded)));
}

#[test]
fn one_version_drops_previous_but_never_current_even_at_zero() {
    let mut model_check = image(
        "three",
        Some("0.1.0-2"),
        true,
        &["ghcr.io/martynovs/wrq-model-check:1"],
    );
    model_check.component = "model-check-image".into();
    let images = vec![
        image("one", Some("0.1.0-1"), true, &["wrq-tla:0.1.0-1"]),
        image("two", Some("0.1.0-2"), true, &["wrq-tla:0.1.0-2"]),
        model_check,
    ];
    let needed = BTreeMap::from([
        ("0.1.0-1".into(), BTreeSet::from(["one".into()])),
        (
            "0.1.0-2".into(),
            BTreeSet::from(["two".into(), "three".into()]),
        ),
    ]);
    for count in [0, 1] {
        let plan = plan_image_prune(
            &images,
            &needed,
            "0.1.0-2",
            Some("0.1.0-1"),
            count,
            &HashSet::new(),
            &[],
        );
        assert!(plan
            .remove
            .contains(&("wrq-tla:0.1.0-1".into(), ImagePruneReason::NotNeeded)));
        assert!(plan
            .keep
            .contains(&("wrq-tla:0.1.0-2".into(), ImagePruneReason::Needed)));
        assert!(plan.keep.contains(&(
            "ghcr.io/martynovs/wrq-model-check:1".into(),
            ImagePruneReason::Needed
        )));
    }
}
