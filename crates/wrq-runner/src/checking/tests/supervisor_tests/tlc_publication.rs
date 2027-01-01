#[test]
fn tlc_publishes_during_a_running_attempt() {
    use std::{
        fs,
        process::Command,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch/tlc-run")).unwrap();
    fs::write(state.join("scratch/tlc-run/queue.chkpt"), "durable").unwrap();
    let path = root.path().to_path_buf();
    let task = std::thread::spawn(move || {
        let mut request = request();
        request.engine = Engine::Tlc;
        request.cap_secs = 300;
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "echo 'Checkpointing completed.'; while [ ! -f state/release ]; do sleep 0.05; done",
        ]);
        crate::supervisor::supervise_started(
            &request,
            &path,
            &mut command,
            Instant::now().checked_sub(Duration::from_secs(60)).unwrap(),
            false,
            Duration::ZERO,
            crate::supervisor_tlc_snapshot::INTERVAL,
        )
        .unwrap();
    });
    let started = Instant::now();
    while !state.join(crate::supervisor_tlc_snapshot::POINTER).exists() {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "live publication timed out"
        );
        crate::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read_to_string(state.join("snapshot-1/queue.chkpt")).unwrap(),
        "durable"
    );
    fs::write(state.join("release"), "").unwrap();
    task.join().unwrap();
}

#[test]
fn tlc_failed_first_publication_keeps_legacy_checkpoint_at_cap() {
    use crate::supervisor::{supervise, ExecFacts};
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch/tlc-run")).unwrap();
    fs::write(state.join("scratch/tlc-run/queue.chkpt"), "checkpoint").unwrap();
    let mut short = request();
    short.engine = Engine::Tlc;
    short.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "mkdir state/tlc-snapshot.new.1; echo 'Checkpointing completed.'; exec sleep 5",
    ]);
    supervise(&short, root.path(), &mut command).unwrap();
    let facts = ExecFacts::load(&state.join("facts.sqlite")).unwrap();
    assert!(facts.cap_exhausted);
    assert_eq!(facts.tla.checkpoint, Some("scratch/tlc-run".into()));
    assert!(facts.cap_reason.unwrap().contains("scratch/tlc-run"));
}

#[test]
fn tlc_publication_retains_checkpoint_at_stop() {
    use crate::supervisor::{supervise, ExecFacts};
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("state/scratch/tlc-run")).unwrap();
    fs::write(root.path().join("state/scratch/tlc-run/queue.chkpt"), "").unwrap();
    let mut short = request();
    short.engine = Engine::Tlc;
    short.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Checkpointing completed.'; exec sleep 5"]);
    supervise(&short, root.path(), &mut command).unwrap();
    let facts = ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
    assert!(facts.cap_exhausted);
    assert_eq!(facts.signal, Some(9));
    assert_eq!(facts.tla.checkpoint, Some("snapshot-1".into()));
    assert_eq!(
        crate::supervisor_tlc_snapshot::read_snapshot(&root.path().join("state"))
            .unwrap()
            .unwrap()
            .directory(),
        Path::new("snapshot-1")
    );
    assert!(root.path().join("state/snapshot-1/queue.chkpt").exists());
}
