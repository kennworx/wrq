use crate::usage::{kib_field, parse, OwnUsage};

const STATUS: &str = "Name:\twrq\nVmHWM:\t   60000 kB\nVmRSS:\t   53556 kB\nThreads:\t7\n";
/// A name with a space and a parenthesis in it; utime 150, stime 50, cutime 80, cstime 20 ticks.
const STAT: &str =
    "1 (wrq (serve)) S 0 1 1 0 -1 4194560 100 0 0 0 150 50 80 20 20 0 7 0 1000 1000000 13000 0";

#[test]
fn the_figures_are_read_from_the_proc_files() {
    assert_eq!(
        parse(STATUS, STAT),
        Some((53556 * 1024, 3000)),
        "own and waited-for children's ticks"
    );
    assert_eq!(kib_field(STATUS, "VmHWM:"), Some(60000 * 1024));
    assert_eq!(kib_field(STATUS, "VmSwap:"), None);
}

#[test]
fn a_file_that_does_not_parse_is_no_reading() {
    assert_eq!(parse(STATUS, "no parenthesis"), None);
    assert_eq!(parse(STATUS, "1 (x) S 0"), None, "too few fields");
    assert_eq!(parse("Name:\twrq\n", STAT), None, "no VmRSS");
}

#[test]
fn the_line_says_memory_cpu_and_for_how_long() {
    let usage = OwnUsage {
        rss_bytes: 53556 * 1024,
        cpu_millis: 6_960_000,
        running_ms: (3 * 3600 + 12 * 60) * 1000,
    };
    assert_eq!(
        usage.line(),
        "runner uses 52.3 MiB and 60.4% CPU averaged over 3h 12m"
    );
    assert_eq!(
        OwnUsage::default().cpu_tenths(),
        0,
        "no division by no time"
    );
}

/// `/proc` is Linux's: elsewhere `own` reads nothing (see `the_version_verb_names_the_version_the_service_runs`).
#[cfg(target_os = "linux")]
#[test]
fn this_process_can_read_its_own_use() {
    use crate::usage::{begin, own};
    begin();
    let burn = std::time::Instant::now();
    while burn.elapsed().as_millis() < 120 {}
    let usage = own().unwrap();
    assert!(usage.rss_bytes > 0 && usage.running_ms >= 120, "{usage:?}");
    assert!(usage.cpu_millis > 0, "the spin above is CPU: {usage:?}");
}
