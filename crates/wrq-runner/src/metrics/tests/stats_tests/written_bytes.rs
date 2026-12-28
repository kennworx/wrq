#[test]
fn cgroup_io_reads_all_devices_and_missing_is_unknown() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let io = root.path().join("docker/a/io.stat");
    fs::write(&io, "8:0 rbytes=9 wbytes=100\n8:1 wbytes=23 rios=1\n").unwrap();
    let cgroups = Cgroups::new(root.path().into());
    let read = cgroups.read_at(&ids(&["a"]), Instant::now());
    assert_eq!(read[0].1.written.as_ref().unwrap().get("8:0"), Some(&100));
    assert_eq!(read[0].1.written.as_ref().unwrap().get("8:1"), Some(&23));
    fs::write(&io, "").unwrap();
    assert_eq!(
        cgroups.read_at(&ids(&["a"]), Instant::now())[0].1.written,
        Some(std::collections::BTreeMap::new())
    );
    fs::remove_file(io).unwrap();
    assert_eq!(
        cgroups.read_at(&ids(&["a"]), Instant::now())[0].1.written,
        None
    );
}

fn listed_jobs(pairs: &[(&str, &str)]) -> Vec<crate::docker::RunningJob> {
    pairs
        .iter()
        .map(|&(id, job)| crate::docker::RunningJob {
            id: id.into(),
            job: job.into(),
            name: id.into(),
            service: None,
            kind: None,
        })
        .collect()
}

#[test]
fn sampler_retains_job_writes_across_container_disappearance() {
    let root = tree();
    for id in ["main", "sidecar", "other", "unknown", "empty"] {
        group(root.path(), &format!("docker/{id}"), MIB, 0, 0);
    }
    for (id, text) in [
        ("main", "8:0 wbytes=100\n"),
        ("sidecar", "8:0 wbytes=50\n"),
        ("other", "8:0 wbytes=7\n"),
        ("empty", ""),
    ] {
        fs::write(root.path().join(format!("docker/{id}/io.stat")), text).unwrap();
    }
    let sampled = crate::stats::Sampled::new(Box::new(Cgroups::new(root.path().into())));
    let listed = listed_jobs;
    let all = listed(&[
        ("main", "one"),
        ("sidecar", "one"),
        ("other", "two"),
        ("unknown", "three"),
        ("empty", "four"),
    ]);
    sampled.sample_jobs(&all);
    sampled.sample_jobs(&all);
    assert_eq!(sampled.written_total("one"), Some(150));
    assert_eq!(sampled.written_total("two"), Some(7));
    assert_eq!(sampled.written_total("three"), None);
    assert_eq!(sampled.written_total("four"), Some(0));
    fs::remove_dir_all(root.path().join("docker/sidecar")).unwrap();
    fs::write(root.path().join("docker/main/io.stat"), "8:0 wbytes=120\n").unwrap();
    sampled.sample_jobs(&listed(&[("main", "one"), ("other", "two")]));
    assert_eq!(sampled.written_total("one"), Some(170));
    sampled.sample_jobs(&listed(&[("other", "two")]));
    assert_eq!(sampled.written_total("one"), Some(170));
    group(root.path(), "docker/other-sidecar", MIB, 0, 0);
    fs::write(
        root.path().join("docker/other-sidecar/io.stat"),
        "8:0 wbytes=50\n",
    )
    .unwrap();
    let cgroups = Cgroups::new(root.path().into());
    sampled.begin_sample();
    let readings = cgroups.read_at(&ids(&["main", "other-sidecar"]), Instant::now());
    assert_eq!(sampled.finish("one"), Some(170));
    assert_eq!(sampled.written_total("one"), None);
    fs::remove_dir_all(root.path().join("docker/other-sidecar")).unwrap();
    sampled.record_jobs(
        &listed(&[("main", "one"), ("other-sidecar", "two")]),
        &readings,
    );
    assert_eq!(
        sampled.written_total("one"),
        None,
        "a sample begun before cleanup cannot recreate the entry"
    );
    sampled.start("one");
    sampled.sample_jobs(&listed(&[("main", "one")]));
    assert_eq!(
        sampled.written_total("one"),
        Some(120),
        "a later attempt starts fresh"
    );
    assert_eq!(
        sampled.written_total("two"),
        Some(57),
        "the unrelated disappeared sidecar remains counted"
    );
}

#[test]
fn finish_retains_sidecars_and_rejects_late_ticks() {
    let root = tree();
    for (id, bytes) in [("main", 100), ("sidecar", 50)] {
        group(root.path(), &format!("docker/{id}"), MIB, 0, 0);
        fs::write(
            root.path().join(format!("docker/{id}/io.stat")),
            format!("8:0 wbytes={bytes}\n"),
        )
        .unwrap();
    }
    group(root.path(), "docker/unknown", MIB, 0, 0);
    group(root.path(), "docker/empty", MIB, 0, 0);
    fs::write(root.path().join("docker/empty/io.stat"), "").unwrap();
    let sampled = crate::stats::Sampled::new(Box::new(Cgroups::new(root.path().into())));
    let pairs = listed_jobs;
    sampled.sample_jobs(&pairs(&[
        ("main", "one"),
        ("sidecar", "one"),
        ("unknown", "unknown"),
        ("empty", "empty"),
    ]));
    fs::remove_dir_all(root.path().join("docker/sidecar")).unwrap();
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(sampled.finish("one"), Some(150));
    assert_eq!(sampled.finish("one"), None);
    assert_eq!(sampled.finish("unknown"), None);
    assert_eq!(sampled.finish("empty"), Some(0));
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(sampled.finish("one"), None);
    sampled.start("one");
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(sampled.finish("one"), Some(100));
    for n in 0..501 {
        sampled.finish(&format!("ended-{n}"));
    }
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(
        sampled.finish("one"),
        Some(100),
        "old tombstones are bounded"
    );
}

#[test]
fn io_stat_requires_valid_written_counters() {
    assert_eq!(
        crate::stats::parse_io_stat(""),
        Some(std::collections::BTreeMap::new())
    );
    let parsed =
        crate::stats::parse_io_stat("8:0 rbytes=1 wbytes=12 extra=4\n8:1 wbytes=8\n").unwrap();
    assert_eq!(parsed.get("8:0"), Some(&12));
    assert_eq!(parsed.get("8:1"), Some(&8));
    assert_eq!(crate::stats::parse_io_stat("8:0 rbytes=1\n"), None);
    assert_eq!(crate::stats::parse_io_stat("garbled\n"), None);
    assert_eq!(crate::stats::parse_io_stat("8:0 wbytes=no\n"), None);
}

#[test]
fn io_samples_keep_each_devices_high_counter() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let io = root.path().join("docker/a/io.stat");
    let cgroups = Cgroups::new(root.path().into());
    let mut written = crate::stats::WrittenBytes::default();
    for text in [
        "8:0 wbytes=100\n8:1 wbytes=0\n",
        "8:0 wbytes=0\n8:1 wbytes=100\n",
    ] {
        fs::write(&io, text).unwrap();
        let readings = cgroups.read_at(&ids(&["a"]), Instant::now());
        written.observe("a", "a", readings[0].1.written.as_ref().unwrap());
    }
    assert_eq!(written.total(), Some(200));
}

#[test]
fn written_bytes_sum_devices_and_containers_and_missing_is_unknown() {
    let mut written = crate::stats::WrittenBytes::default();
    assert_eq!(written.total(), None);
    written.observe("a", "a", &[("8:0".into(), 100)].into());
    written.observe("a", "a", &[("8:1".into(), 20)].into());
    written.observe("b", "b", &[("8:0".into(), 3)].into());
    assert_eq!(written.total(), Some(123));
    // No further observation of a: its last value remains after it disappears.
    written.observe("b", "b", &[("8:0".into(), 2)].into());
    assert_eq!(written.total(), Some(123));
    let saved = serde_json::to_string(&written).unwrap();
    let restored: crate::stats::WrittenBytes = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored.total(), Some(123));
    let mut zero = crate::stats::WrittenBytes::default();
    zero.observe("a", "a", &[("8:0".into(), 0)].into());
    assert_eq!(zero.total(), Some(0));
}
