//! Exercise the GitHub workflow without a live API or remote checkout.

use std::process::Command;

#[test]
fn github_gate_status_publishes_and_gates_the_pushed_commit() {
    let out = Command::new("bash")
        .arg("just/tests/github-gate-status-test.sh")
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .expect("run GitHub gate status test");
    assert!(
        out.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
