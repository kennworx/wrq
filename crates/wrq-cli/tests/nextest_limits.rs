//! Self-test of the test time limits: the `limits` profile of `.config/nextest.toml` has to
//! report a test over the soft limit as SLOW and terminate one over the hard limit, or the limits
//! rot without anyone noticing. It needs no Docker, only `cargo` and `cargo-nextest`.
//!
//! The fixtures do not sleep the real 6 s and 11 s: that would make this test itself longer than
//! the limits it checks. The profile's own numbers (5 s, two periods) are read and asserted, then
//! scaled down by [`SCALE`] into a copy of the config, and the fixtures sleep 1.2 and more than 2
//! periods of the copy: the same ratios, a fifth of the time.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site"
)]
use std::{fs, path::Path, process::Command};

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.config/nextest.toml");

/// The fixtures' sleeps are for this scale: the real 5 s period becomes 1 s.
const SCALE: u64 = 5;

/// `[workspace]` makes the fixture its own root: the CI container keeps `TMPDIR` inside the checkout, whose
/// workspace cargo would otherwise find above it.
const FIXTURE_MANIFEST: &str =
    "[package]\nname = \"fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n";

/// A quick test, one that passes after its soft limit (1.2 periods of the scaled copy), and one that
/// sleeps far past its hard limit (2 periods) and is cut off by it.
const FIXTURE_TESTS: &str = r"
use std::{thread::sleep, time::Duration};
#[test]
fn quick() {
    sleep(Duration::from_millis(100));
}
#[test]
fn passes_after_the_soft_limit() {
    sleep(Duration::from_millis(1200));
}
#[test]
fn cut_off_at_the_hard_limit() {
    sleep(Duration::from_millis(3000));
}
";

/// `(period in seconds, terminate-after)` of the `limits` profile, read from the real config.
fn limits_profile() -> (u64, u64) {
    let config = fs::read_to_string(CONFIG).unwrap();
    let section = config
        .split("[profile.limits]")
        .nth(1)
        .expect("the config has a [profile.limits] section");
    let line = section
        .lines()
        .find(|line| line.starts_with("slow-timeout"))
        .expect("the limits profile sets slow-timeout");
    let number_after = |key: &str| -> u64 {
        let (_, rest) = line.split_once(key).expect("the key is on the line");
        let digits: String = rest
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect();
        digits.parse().unwrap()
    };
    (number_after("period"), number_after("terminate-after"))
}

/// Run the fixture crate under a copy of the limits profile scaled down by [`SCALE`], with nothing of
/// this run's own nextest or coverage environment, and return nextest's exit success and output.
fn run_fixture(scaled_period_ms: u64, terminate_after: u64) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("Cargo.toml"), FIXTURE_MANIFEST).unwrap();
    fs::create_dir(root.join("tests")).unwrap();
    fs::write(root.join("tests/limits.rs"), FIXTURE_TESTS).unwrap();
    let scaled = root.join("limits.toml");
    fs::write(
        &scaled,
        format!(
            "[profile.limits]\nslow-timeout = {{ period = \"{scaled_period_ms}ms\", terminate-after = {terminate_after} }}\n"
        ),
    )
    .unwrap();
    let mut command = Command::new("cargo");
    command
        .current_dir(root)
        .args([
            "nextest",
            "run",
            "--color",
            "never",
            "--no-fail-fast",
            "--profile",
            "limits",
        ])
        .arg("--config-file")
        .arg(&scaled);
    for (key, _) in std::env::vars() {
        if matches!(
            key.as_str(),
            "RUSTFLAGS"
                | "CARGO_ENCODED_RUSTFLAGS"
                | "RUSTDOCFLAGS"
                | "LLVM_PROFILE_FILE"
                | "CARGO_TARGET_DIR"
                | "RUSTC_WORKSPACE_WRAPPER"
        ) || key.starts_with("CARGO_LLVM_COV")
            || key.starts_with("NEXTEST")
        {
            command.env_remove(key);
        }
    }
    let output = command.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

fn lines_with<'a>(text: &'a str, status: &str, name: &str) -> Vec<&'a str> {
    text.lines()
        .filter(|line| line.trim_start().starts_with(status) && line.ends_with(name))
        .collect()
}

#[test]
fn the_limits_profile_marks_a_test_slow_after_5_s_and_terminates_it_after_10_s() {
    let (period, terminate_after) = limits_profile();
    assert_eq!(
        (period, terminate_after),
        (5, 2),
        "the owner's limits are 5 s soft and 10 s hard; change this test with them"
    );
    assert!(Path::new(CONFIG).exists());

    let (passed, text) = run_fixture(period * 1000 / SCALE, terminate_after);

    assert!(!passed, "the terminated fixture must fail the run:\n{text}");
    assert!(
        !lines_with(&text, "TIMEOUT", "cut_off_at_the_hard_limit").is_empty(),
        "the test over the hard limit is terminated:\n{text}"
    );
    assert!(
        lines_with(&text, "PASS", "cut_off_at_the_hard_limit").is_empty(),
        "and does not pass:\n{text}"
    );
    assert_eq!(
        lines_with(&text, "PASS", "passes_after_the_soft_limit").len(),
        1,
        "the test between the limits passes:\n{text}"
    );
    assert!(
        !lines_with(&text, "SLOW", "passes_after_the_soft_limit").is_empty(),
        "and is reported slow:\n{text}"
    );
    assert!(
        lines_with(&text, "SLOW", "quick").is_empty(),
        "a quick test is not reported slow:\n{text}"
    );
    assert_eq!(lines_with(&text, "PASS", "quick").len(), 1, "{text}");
}
