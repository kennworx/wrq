use super::*;
use std::time::Duration;

#[test]
fn host_pressure_requires_psi_and_reports_load_per_host_cpu() {
    let proc = tempfile::tempdir().unwrap();
    let root = proc.path();
    let cpus = online_cpus("cpu 1\ncpu0 1\ncpu2 1\nintr 0\n").unwrap();
    assert!(host(root, cpus).is_none());
    fs::create_dir(root.join("pressure")).unwrap();
    fs::write(
        root.join("pressure/cpu"),
        "some avg10=10.01 avg60=2.50 avg300=0.00 total=4000000\nfull avg10=99.00 total=1\n",
    )
    .unwrap();
    assert!(host(root, cpus).is_none());
    fs::write(root.join("loadavg"), "6.00 4.17 3.50 1/700 2\n").unwrap();
    let (live, total) = host(root, cpus).unwrap();
    assert_eq!(
        (live.avg10, live.avg60, live.load1_per_cpu, total),
        (10.01, 2.5, 3.0, 4_000_000)
    );
    assert!(some_field::<u64>("full total=11\n", "total").is_none());
}

#[test]
fn interval_pressure_rebaselines_when_cpu_pressure_is_missing_or_resets() {
    let mut clock = HostClock::default();
    let now = Instant::now();
    let mut read = |total, seconds| {
        clock.observe(
            total,
            now + Duration::from_secs(seconds),
            wrq_core::UnixMillis::from_millis(seconds * 1000),
        )
    };
    assert_eq!(read(Some(10), 0), None);
    assert_eq!(
        read(Some(500_010), 2).unwrap().segment().unwrap().share_ppm,
        250_000
    );
    assert_eq!(read(Some(5), 3), None);
    assert_eq!(read(None, 4), None);
    assert_eq!(read(Some(50), 5), None);
    assert_eq!(read(Some(50), 5), None);
}
