/// A container's cgroup under `root`, as the kernel keeps one: `memory.current` of `current` bytes
/// of which `inactive` are inactive file cache, and `usage_usec` of CPU time.
fn group(root: &Path, scope: &str, current: u64, inactive: u64, usage_usec: u64) {
    let dir = root.join(scope);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("memory.current"), format!("{current}\n")).unwrap();
    fs::write(
        dir.join("memory.stat"),
        format!("anon 1\ninactive_file {inactive}\nactive_file 5\n"),
    )
    .unwrap();
    fs::write(
        dir.join("cpu.stat"),
        format!("usage_usec {usage_usec}\nuser_usec 1\nsystem_usec 1\n"),
    )
    .unwrap();
}

fn tree() -> tempfile::TempDir {
    tempfile::tempdir_in("../../tmp").unwrap()
}

#[test]
fn memory_is_the_groups_current_less_its_inactive_file_cache() {
    let root = tree();
    group(
        root.path(),
        "system.slice/docker-a.scope",
        30 * MIB,
        10 * MIB,
        0,
    );
    let cgroups = Cgroups::new(root.path().into());
    let read = cgroups.read_at(&ids(&["a"]), Instant::now());
    assert_eq!(read[0].1.memory, 20 * MIB);
}

#[test]
fn cpu_is_the_growth_of_usage_usec_over_the_time_between_two_readings_in_thousandths_of_a_cpu() {
    let root = tree();
    let scope = "user.slice/user-1000.slice/user@1000.service/libpod-b.scope";
    group(root.path(), scope, MIB, 0, 1_000_000);
    fs::write(
        root.path().join(scope).join("cpu.stat"),
        "usage_usec 1000000\nthrottled_usec 123\n",
    )
    .unwrap();
    let pressure = root.path().join(scope).join("cpu.pressure");
    fs::write(&pressure, "some avg10=0.00 total=600\nfull total=400\n").unwrap();
    let cgroups = Cgroups::new(root.path().into());
    let start = Instant::now();
    let first = cgroups.read_at(&ids(&["b"]), start);
    fs::remove_file(pressure).unwrap();
    assert_eq!(first[0].1.cpu_sampled_at_ms, None);
    assert_eq!(first[0].1.cpu_usage_usec, Some(1_000_000));
    assert_eq!(first[0].1.cpu_throttled_usec, Some(123));
    assert_eq!(first[0].1.cpu_pressure_usec, Some(600));
    assert_eq!(
        first[0].1.cpu_millis, 0,
        "no earlier reading to compare with"
    );
    // 1.5 CPU-seconds in 2 s of wall time: three quarters of one CPU.
    group(root.path(), scope, MIB, 0, 2_500_000);
    let second = cgroups.read_at(&ids(&["b"]), start + Duration::from_secs(2));
    assert!(second[0].1.cpu_sampled_at_ms.is_some());
    assert_eq!(
        second[0].1,
        Reading {
            written: None,
            cpu_millis: 750,
            cpu_sampled_at_ms: second[0].1.cpu_sampled_at_ms,
            cpu_usage_usec: Some(2_500_000),
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            memory_peak: None,
            split: None,
            memory: MIB,
            quota_memory: None,
            clean_file: None
        }
    );
    // A second CPU at full tilt, a whole second later.
    group(root.path(), scope, MIB, 0, 4_500_000);
    let third = cgroups.read_at(&ids(&["b"]), start + Duration::from_secs(3));
    assert_eq!(third[0].1.cpu_millis, 2000);
}

#[test]
fn a_container_with_no_group_is_looked_for_at_once_then_only_every_few_seconds() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    assert_eq!(cgroups.read_at(&ids(&["a", "late"]), now).len(), 1);
    // The group appears, but the walk for it is not due: no reading inside the interval.
    group(root.path(), "docker/late", 2 * MIB, 0, 0);
    let soon = now + SEARCH_AGAIN - Duration::from_millis(1);
    assert_eq!(cgroups.read_at(&ids(&["a", "late"]), soon).len(), 1);
    let due = now + SEARCH_AGAIN;
    let read = cgroups.read_at(&ids(&["a", "late"]), due);
    assert_eq!(read.len(), 2);
    assert_eq!(
        read[1],
        (
            "late".into(),
            Reading {
                cpu_millis: 0,
                cpu_sampled_at_ms: None,
                cpu_usage_usec: Some(0),
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                memory_peak: None,
                split: None,
                memory: 2 * MIB,
                written: None,
                quota_memory: None,
                clean_file: None
            }
        )
    );
}

#[test]
fn a_container_not_looked_for_before_is_looked_for_at_once_inside_the_interval() {
    let root = tree();
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now), []);
    group(root.path(), "docker/b", MIB, 0, 0);
    let read = cgroups.read_at(&ids(&["a", "b"]), now + Duration::from_secs(1));
    assert_eq!(read.len(), 1, "b is new, so the walk is made now");
    assert_eq!(read[0].0, "b");
}

#[test]
fn a_group_that_is_removed_is_no_reading_and_is_found_again_where_it_returns_after_the_interval() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now).len(), 1);
    fs::remove_dir_all(root.path().join("docker/a")).unwrap();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now), []);
    group(root.path(), "elsewhere/docker-a.scope", 3 * MIB, 0, 0);
    assert_eq!(
        cgroups.read_at(&ids(&["a"]), now),
        [],
        "not walked again yet"
    );
    let later = cgroups.read_at(&ids(&["a"]), now + SEARCH_AGAIN);
    assert_eq!(later[0].1.memory, 3 * MIB);
}

#[test]
fn without_memory_stat_or_cpu_stat_memory_is_the_current_and_cpu_is_nothing() {
    let root = tree();
    let dir = root.path().join("docker/a");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("memory.current"), "4096\n").unwrap();
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    let read = cgroups.read_at(&ids(&["a"]), now);
    assert_eq!(
        read[0].1,
        Reading {
            cpu_millis: 0,
            cpu_sampled_at_ms: None,
            cpu_usage_usec: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            memory_peak: None,
            split: None,
            memory: 4096,
            written: None,
            quota_memory: None,
            clean_file: None
        }
    );
    // A file that is not a number is no reading.
    fs::write(dir.join("memory.current"), "max\n").unwrap();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now), []);
    // No containers, nothing read, nothing walked.
    assert_eq!(cgroups.read_at(&[], now), []);
}

#[test]
fn container_memory_keeps_the_split_and_omits_missing_stats() {
    let fake = crate::MockEngine::new();
    let root = fake.cgroup_root();
    group(&root, "docker/a", 30 * MIB, 10 * MIB, 0);
    group(&root, "docker/b", 20 * MIB, 5 * MIB, 0);
    fs::write(
        root.join("docker/a/memory.stat"),
        "anon 1048576\nfile 2097152\nactive_file 1048576\ninactive_file 10485760\n",
    )
    .unwrap();
    fs::write(
        root.join("docker/b/memory.stat"),
        "anon 3145728\nfile 4194304\nactive_file 2097152\ninactive_file 5242880\n",
    )
    .unwrap();
    let cgroups = Cgroups::new(root.clone());
    let readings = cgroups.read_at(&ids(&["a", "b"]), Instant::now());
    let split = crate::stats::container_memory(
        &readings,
        &[container("a", "job"), container("b", "db")],
        false,
    );
    assert_eq!(
        serde_json::to_value(&split).unwrap(),
        serde_json::json!({"job":{"anon_mib":1,"file_mib":2,"active_file_mib":1,"current_mib":30,"container_name":"job-1"},"db":{"anon_mib":3,"file_mib":4,"active_file_mib":2,"current_mib":20,"container_name":"db-1"}})
    );
    assert_eq!(usage(&readings).1, 35 * MIB);
    let ci = container("a", "workflow");
    assert!(crate::stats::container_memory(&readings, &[ci], true).contains_key("workflow-1"));
    fs::remove_file(root.join("docker/b/memory.stat")).unwrap();
    let readings = cgroups.read_at(&ids(&["a", "b"]), Instant::now());
    let split = crate::stats::container_memory(
        &readings,
        &[container("a", "job"), container("b", "db")],
        false,
    );
    assert!(!split.contains_key("db"));
    fs::write(root.join("docker/a/io.stat"), "8:0 wbytes=123\n").unwrap();
    fs::remove_file(root.join("docker/a/memory.current")).unwrap();
    assert!(cgroups.read_at(&ids(&["a"]), Instant::now()).is_empty());
}

#[test]
fn quota_counts_unreclaimable_cgroup_memory_not_clean_cache() {
    let fake = crate::MockEngine::new();
    let root = fake.cgroup_root();
    group(&root, "docker/a", 100 * MIB, 30 * MIB, 0);
    group(&root, "docker/b", 100 * MIB, 30 * MIB, 0);
    let stat = |anon, dirty, writeback| {
        format!("anon {anon}\nshmem 0\nkernel 0\nslab_reclaimable 0\nfile_dirty {dirty}\nfile_writeback {writeback}\ninactive_file {}\nactive_file {}\n", 30 * MIB, 60 * MIB)
    };
    for id in ["a", "b"] {
        fs::write(
            root.join(format!("docker/{id}/memory.stat")),
            stat(10 * MIB, 0, 0),
        )
        .unwrap();
    }
    let cgroups = Cgroups::new(root.clone());
    let read = || cgroups.read_at(&ids(&["a", "b"]), Instant::now());
    let containers = [container("a", "job"), container("b", "db")];
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_none());
    fs::write(root.join("docker/a/memory.stat"), stat(95 * MIB, 0, 0)).unwrap();
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_some());
    fs::write(
        root.join("docker/a/memory.stat"),
        stat(10 * MIB, 50 * MIB, 40 * MIB),
    )
    .unwrap();
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_some());
    assert!(quota_breach(&read()[..1], &containers, 99 * MIB, false).is_some());
    fs::remove_file(root.join("docker/a/memory.stat")).unwrap();
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_some());
}

#[test]
fn usage_sums_the_readings() {
    let readings = [
        (
            "a".into(),
            Reading {
                written: None,
                cpu_millis: 125,
                cpu_sampled_at_ms: None,
                cpu_usage_usec: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                memory_peak: None,
                split: None,
                memory: MIB,
                quota_memory: None,
                clean_file: None,
            },
        ),
        (
            "b".into(),
            Reading {
                written: None,
                cpu_millis: 75,
                cpu_sampled_at_ms: None,
                cpu_usage_usec: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                memory_peak: None,
                split: None,
                memory: 2 << 10,
                quota_memory: None,
                clean_file: None,
            },
        ),
    ];
    assert_eq!(usage(&readings), (200, MIB + (2 << 10)));
    assert_eq!(usage(&[]), (0, 0));
}
