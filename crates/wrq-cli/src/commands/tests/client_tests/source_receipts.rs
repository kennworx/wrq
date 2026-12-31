fn make_container_worktree() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let status = std::process::Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::write(
        dir.path().join("compose.yml"),
        "services: {job: {image: alpine}}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".wrq.toml"),
        "[jobs.gate]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n",
    )
    .unwrap();
    dir
}

#[test]
fn source_digest_command_prints_json_and_text() {
    use crate::client::source_digest;

    let dir = make_container_worktree();
    let mut json_out = Vec::new();
    let code = source_digest(
        &crate::cli::SourceDigestArgs {
            dir: Some(dir.path().to_path_buf()),
            json: true,
        },
        &mut json_out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_slice(&json_out).unwrap();
    let tree_sha = parsed["source_tree_sha256"].as_str().unwrap().to_owned();
    let archive_sha = parsed["archive_sha256"].as_str().unwrap().to_owned();
    assert!(tree_sha.starts_with("sha256:"));
    assert!(archive_sha.starts_with("sha256:"));
    assert_eq!(parsed["file_count"].as_u64(), Some(2));

    let mut text_out = Vec::new();
    let code = source_digest(
        &crate::cli::SourceDigestArgs {
            dir: Some(dir.path().to_path_buf()),
            json: false,
        },
        &mut text_out,
    )
    .unwrap();
    assert_eq!(code, 0);
    let text = String::from_utf8(text_out).unwrap();
    assert!(text.contains(&tree_sha), "{text}");
    assert!(text.contains(&archive_sha), "{text}");
}

// r[verify client.submit-receipt]
#[test]
fn submit_receipt_verification_and_coordinator_enforcement() {
    use crate::client::verify_submit_receipt;
    use std::fs;
    use wrq_manager::{Manager, Request, SqliteStore, Submission};

    let dir = make_container_worktree();
    let pkg = crate::source::package(dir.path(), 1024 * 1024).unwrap();
    let tree_sha = pkg.source_tree_sha256;
    let archive_sha = pkg.archive_sha256;
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        1_000,
    )
    .unwrap();
    let mut sub = Submission {
        id: "receipt-job".into(),
        source: crate::source::identify(dir.path()).unwrap().1,
        job_file: fs::read_to_string(dir.path().join(".wrq.toml")).unwrap(),
        name: "gate".into(),
        args: vec![],
        archive: pkg.archive.clone(),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: None,
        expect_source_sha256: Some(tree_sha.clone()),
    };
    let mut req = Request::new("submit");
    req.submission = Some(sub.clone());
    let resp = coordinator.handle(&req, 1_000).unwrap();
    let job = &resp.jobs[0];
    assert_eq!(job.archive_sha256.as_deref(), Some(archive_sha.as_str()));
    assert_eq!(job.source_tree_sha256.as_deref(), Some(tree_sha.as_str()));

    verify_submit_receipt(
        Some(job),
        Some(&(archive_sha.clone(), tree_sha.clone())),
        true,
    )
    .unwrap();
    let bad_sha = format!("sha256:{}", "0".repeat(64));
    let _ = verify_submit_receipt(Some(job), Some(&(bad_sha.clone(), tree_sha.clone())), true)
        .unwrap_err();
    let _ = verify_submit_receipt(
        Some(job),
        Some(&(archive_sha.clone(), bad_sha.clone())),
        true,
    )
    .unwrap_err();
    let _ = verify_submit_receipt(None, Some(&(archive_sha.clone(), tree_sha.clone())), true)
        .unwrap_err();
    verify_submit_receipt(None, Some(&(archive_sha.clone(), tree_sha.clone())), false).unwrap();
    let mut unacked = job.clone();
    unacked.archive_sha256 = None;
    let _ = verify_submit_receipt(
        Some(&unacked),
        Some(&(archive_sha.clone(), tree_sha.clone())),
        true,
    )
    .unwrap_err();
    let mut unacked_tree = job.clone();
    unacked_tree.source_tree_sha256 = None;
    let _ = verify_submit_receipt(
        Some(&unacked_tree),
        Some(&(archive_sha.clone(), tree_sha.clone())),
        true,
    )
    .unwrap_err();
    verify_submit_receipt(Some(job), None, false).unwrap();

    assert_eq!(
        crate::client::check_expected_source_sha256(None, &tree_sha).unwrap(),
        None
    );
    assert_eq!(
        crate::client::check_expected_source_sha256(Some(&tree_sha), &tree_sha).unwrap(),
        Some(tree_sha.clone())
    );
    let _ = crate::client::check_expected_source_sha256(Some(&bad_sha), &archive_sha).unwrap_err();
    let _ = crate::client::check_expected_source_sha256(Some("bad"), &archive_sha).unwrap_err();
    let json_rec = crate::client::submit_json_record(
        None,
        "receipt-job".into(),
        Some((archive_sha.clone(), tree_sha.clone())),
    );
    assert_eq!(json_rec["archive_sha256"], archive_sha);
    assert_eq!(json_rec["source_tree_sha256"], tree_sha);
    assert!(
        crate::client::submit_json_record(Some("Spec.cfg".into()), "m".into(), None)
            .get("archive_sha256")
            .is_none()
    );

    sub.id = "receipt-mismatch".into();
    sub.expect_source_sha256 = Some(bad_sha);
    req.submission = Some(sub);
    let err = coordinator.handle(&req, 2_000).unwrap_err().to_string();
    assert!(err.contains("source tree digest mismatch"), "{err}");
}
