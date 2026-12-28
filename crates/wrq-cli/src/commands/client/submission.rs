//! Job preparation, source receipts and submission.
//! Packages selected inputs and hands foreground jobs to the wait commands.

use super::{
    config, fs, interrupted, source, transport, wait, AtomicBool, Context, JobArgs, Ordering,
    Request, Result, Submission, Write,
};

pub(crate) fn source_digest(
    args: &crate::cli::SourceDigestArgs,
    out: &mut impl Write,
) -> Result<u8> {
    let cwd = match &args.dir {
        Some(dir) => dir.clone(),
        None => std::env::current_dir()?,
    };
    let (root, _) = source::identify(&cwd)?;
    let cap = transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?;
    let pkg = source::package(&root, cap)?;
    if args.json {
        serde_json::to_writer(
            &mut *out,
            &serde_json::json!({
                "source_tree_sha256": pkg.source_tree_sha256,
                "archive_sha256": pkg.archive_sha256,
                "file_count": pkg.file_count,
            }),
        )?;
        writeln!(out)?;
    } else {
        writeln!(out, "source_tree_sha256: {}", pkg.source_tree_sha256)?;
        writeln!(out, "archive_sha256: {}", pkg.archive_sha256)?;
        writeln!(out, "files: {}", pkg.file_count)?;
    }
    Ok(0)
}

pub(crate) fn verify_submit_receipt(
    reply_job: Option<&wrq_manager::Job>,
    local_receipt: Option<&(String, String)>,
    require_ack: bool,
) -> Result<()> {
    let Some((local_archive, local_tree)) = local_receipt else {
        return Ok(());
    };
    let Some(job) = reply_job else {
        anyhow::ensure!(
            !require_ack,
            "coordinator did not return a job record to confirm --expect-source-sha256"
        );
        return Ok(());
    };
    match job.archive_sha256.as_deref() {
        Some(remote) => anyhow::ensure!(
            remote == local_archive,
            "coordinator archive_sha256 mismatch: expected {local_archive}, got {remote}"
        ),
        None => anyhow::ensure!(
            !require_ack,
            "coordinator did not acknowledge archive_sha256 for --expect-source-sha256"
        ),
    }
    match job.source_tree_sha256.as_deref() {
        Some(remote) => anyhow::ensure!(
            remote == local_tree,
            "coordinator source_tree_sha256 mismatch: expected {local_tree}, got {remote}"
        ),
        None => anyhow::ensure!(
            !require_ack,
            "coordinator did not acknowledge source_tree_sha256 for --expect-source-sha256"
        ),
    }
    Ok(())
}

pub(crate) fn submit_json_record(
    configuration: Option<String>,
    id: String,
    local_receipt: Option<(String, String)>,
) -> serde_json::Value {
    let mut record =
        serde_json::json!({"configuration": configuration, "path": configuration, "id": id});
    if let Some((archive_sha256, source_tree_sha256)) = local_receipt {
        if let Some(obj) = record.as_object_mut() {
            obj.insert("archive_sha256".into(), serde_json::json!(archive_sha256));
            obj.insert(
                "source_tree_sha256".into(),
                serde_json::json!(source_tree_sha256),
            );
        }
    }
    record
}

fn submit_configuration(args: &JobArgs, submission: &Submission) -> Result<Option<String>> {
    if args.json
        && wrq_core::JobFile::parse(&submission.job_file)?.kind(&submission.name)?
            == wrq_core::Kind::Tla
    {
        Ok(submission
            .tla
            .as_ref()
            .map(|input| input.configuration.clone()))
    } else {
        Ok(None)
    }
}

pub(super) fn submit(
    args: &JobArgs,
    foreground: bool,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    if let Some(id) = &args.from {
        return submit_from(id, args.size, out);
    }
    let submissions = prepare(args, foreground)?;
    let mut records = Vec::new();
    for prepared in submissions {
        let submission = prepared.submission;
        let local_receipt = prepared.receipt;
        let configuration = submit_configuration(args, &submission)?;
        let id = submission.id.clone();
        let worktree = submission.source.worktree.clone();
        let lease = submission.lease.clone();
        let mut request = Request::new("submit");
        request.submission = Some(with_lease_window(submission)?);
        let reply = match transport::call(&request) {
            Ok(reply) => reply,
            Err(error) => {
                if foreground && stop.load(Ordering::Relaxed) {
                    return Ok(interrupted(&id, true));
                }
                if args.json && !records.is_empty() {
                    serde_json::to_writer(&mut *out, &records)?;
                    writeln!(out)?;
                }
                return Err(error);
            }
        };
        verify_submit_receipt(
            reply.jobs.first(),
            local_receipt.as_ref(),
            args.expect_source_sha256.is_some(),
        )?;
        let lease = if reply
            .jobs
            .first()
            .is_some_and(|job| job.phase == wrq_runner::Phase::Ended)
        {
            None
        } else {
            lease
        };
        if foreground {
            let code = match wait(&id, lease, args.sidecars, out, stop) {
                Ok(code) => code,
                // Losing a wait reply does not mean the Job failed. Leave its lease to expire.
                Err(error) if error.is::<transport::ExecDeadline>() => return Err(error),
                Err(error) => {
                    let mut cancel = Request::new("cancel");
                    cancel.id = Some(id.clone());
                    cancel.worktree = Some(worktree);
                    if let Err(cancel_error) = transport::cancel_once(&cancel) {
                        eprintln!("wrq: job {id}: cancellation could not be delivered: {cancel_error}; the foreground lease will expire");
                    }
                    return Err(error);
                }
            };
            if code != 0 {
                return Ok(code);
            }
        } else if args.json {
            records.push(submit_json_record(configuration, id, local_receipt));
        } else {
            writeln!(out, "{id}")?;
        }
    }
    if args.json {
        serde_json::to_writer(&mut *out, &records)?;
        writeln!(out)?;
    }
    Ok(0)
}

pub(crate) fn with_lease_window(
    mut submission: wrq_manager::Submission,
) -> Result<wrq_manager::Submission> {
    if submission.lease.is_some() {
        // The lease already runs while submit's reply is in flight. After that,
        // allow initial replay (or the last successful renewal's reply), the first
        // failed renewal, and the final in-flight retry, plus two polls.
        let reconnect = transport::number("WRQ_RECONNECT_SECS", transport::RECONNECT_SECONDS)?;
        let call = transport::number("WRQ_CALL_SECS", transport::LEASE_CALL_SECONDS)?;
        let poll = transport::number("WRQ_POLL_MS", 500)?;
        submission.lease_window_ms = Some(
            reconnect
                .saturating_add(transport::submit_timeout_seconds(call))
                .saturating_add(call.saturating_mul(3))
                .saturating_mul(1000)
                .saturating_add(poll.saturating_mul(2)),
        );
    }
    Ok(submission)
}

fn submit_from(id: &str, size: Option<wrq_core::Size>, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new("submit-from");
    request.id = Some(id.to_owned());
    request.replacement_size = size;
    request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    transport::call(&request)?;
    writeln!(out, "{id}")?;
    Ok(0)
}

struct PreparedSubmission {
    submission: Submission,
    receipt: Option<(String, String)>,
}

pub(crate) fn check_expected_source_sha256(
    raw: Option<&str>,
    actual: &str,
) -> Result<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let expected = wrq_manager::normalize_sha256_digest(raw)?;
    anyhow::ensure!(
        actual == expected,
        "source tree digest mismatch: expected {expected}, got {actual}"
    );
    Ok(Some(expected))
}

fn prepare(args: &JobArgs, foreground: bool) -> Result<Vec<PreparedSubmission>> {
    let name = args.name.as_deref().context("missing job name")?;
    let cwd = std::env::current_dir()?;
    let (root, mut source) = source::identify(&cwd)?;
    let owner = config::effective()?.owner.value;
    source.owner = (!owner.is_empty()).then_some(owner);
    let path = args
        .file
        .clone()
        .or_else(|| wrq_core::find_job_file(&cwd, &root, std::path::Path::is_file))
        .context("no .wrq.toml found up to the git root; use -f FILE")?;
    let text = fs::read_to_string(&path)?;
    let file = wrq_core::JobFile::parse(&text)?;
    let kind = file.kind(name)?;
    let legacy_text = wrq_core::JobFile::legacy_text(&text)?;
    let selected = if kind == wrq_core::Kind::Tla || !args.config.is_empty() {
        let dir = fs::canonicalize(&path)?;
        Some(crate::tla_select::select_configurations(
            &file,
            name,
            &args.config,
            dir.parent().context("job file has no parent")?,
            &root,
        )?)
    } else {
        None
    };
    if kind != wrq_core::Kind::Container {
        anyhow::ensure!(
            args.expect_source_sha256.is_none(),
            "--expect-source-sha256 applies only to container jobs"
        );
        return crate::tla::prepare(
            args,
            foreground,
            &path,
            &legacy_text,
            &file,
            &source,
            selected.as_deref(),
        )
        .map(|list| {
            list.into_iter()
                .map(|submission| PreparedSubmission {
                    submission,
                    receipt: None,
                })
                .collect()
        });
    }
    anyhow::ensure!(args.size.is_none(), "--size applies only to TLA jobs");
    let pkg = source::package(
        &root,
        transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?,
    )?;
    let expect_source_sha256 = check_expected_source_sha256(
        args.expect_source_sha256.as_deref(),
        &pkg.source_tree_sha256,
    )?;
    Ok(vec![PreparedSubmission {
        submission: Submission {
            id: uuid::Uuid::new_v4().simple().to_string(),
            source,
            job_file: legacy_text.into_owned(),
            rerun_on_loss: file.rerun_on_loss(name)?,
            critical: args.critical,
            no_cache: args.no_cache,
            name: name.to_owned(),
            args: args.args.clone(),
            archive: pkg.archive,
            lease: foreground.then(|| uuid::Uuid::new_v4().simple().to_string()),
            lease_window_ms: None,
            tla: None,
            expect_source_sha256,
        },
        receipt: Some((pkg.archive_sha256, pkg.source_tree_sha256)),
    }])
}
