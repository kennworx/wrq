//! Check committed submission inputs and the runtime image smoke verdict.

use std::path::Path;
use std::process::Command;

#[test]
fn runner_image_smoke_submits_committed_tree() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let out = Command::new("bash")
        .arg("just/tests/runner-image-smoke-test.sh")
        .current_dir(root)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
