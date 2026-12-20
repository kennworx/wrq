//! TLA packaging and identity at submit time; no local checker installation is needed.
use crate::{cli::JobArgs, transport};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{fs, io::Write, path::Path};
use wrq_coordinator::{Request, Source, Submission};
use wrq_core::{JobFile, TlaInput, TlaLimits};

#[expect(
    clippy::too_many_lines,
    reason = "preparation keeps the submission checks together"
)]
pub(crate) fn prepare(
    args: &JobArgs,
    foreground: bool,
    path: &Path,
    text: &str,
    file: &JobFile,
    source: &Source,
    selected: Option<&[wrq_core::TlaCfg]>,
) -> Result<Vec<Submission>> {
    let name = args.name.as_deref().context("missing job name")?;
    let policy = transport::call(&Request::new("capabilities"))?
        .tla_policy
        .context("coordinator did not advertise TLA policy; update the coordinator")?;
    ensure!(
        !foreground || !policy.refuse_run,
        "TLA and Quint jobs must use submit and wait"
    );
    if let Some(job) = file.quint(name)? {
        ensure!(
            args.args.is_empty(),
            "Quint jobs do not accept command arguments after --"
        );
        let identity = policy
            .quint_identity(job.engine)
            .context("host has no engine identity configured for the selected checker")?;
        let root = Path::new(&source.worktree);
        let dir = fs::canonicalize(path)?
            .parent()
            .context("job file has no parent")?
            .to_path_buf();
        let model_path = dir
            .strip_prefix(root)
            .context("job file must be within the source worktree")?
            .join(&job.model);
        let model = model_path
            .to_str()
            .context("Quint model path is not UTF-8")?;
        ensure!(
            wrq_core::is_safe_model_path(model),
            "invalid Quint model path"
        );
        let contents = crate::source::quint_contents(
            root,
            model,
            TlaLimits {
                bytes: policy.max_bytes,
                entries: policy.max_entries,
            },
        )?;
        let id = wrq_core::tla_id(&wrq_core::tla_manifest(
            &job.module,
            &contents,
            &job.identity_options(model),
            &identity,
        ));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&contents.tarball()?)?;
        let bytes = encoder.finish()?;
        let cap = transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?;
        ensure!(
            bytes.len() as u64 <= cap,
            "archive exceeds compressed size cap ({cap} bytes)"
        );
        return Ok(vec![Submission {
            id,
            source: source.clone(),
            job_file: text.to_owned(),
            name: name.to_owned(),
            args: vec![],
            archive: STANDARD.encode(bytes),
            lease: foreground.then(|| uuid::Uuid::new_v4().simple().to_string()),
            lease_window_ms: None,
            rerun_on_loss: job.rerun_on_loss,
            critical: args.critical,
            tla: Some(TlaInput {
                configuration: model.into(),
                size: args.size,
                identity,
            }),
        }]);
    }
    let job = file.tla(name)?.context("missing TLA declaration")?;
    ensure!(
        args.args.is_empty(),
        "TLA jobs do not accept command arguments after --"
    );
    let dir = path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&job.model_dir);
    let limits = TlaLimits {
        bytes: policy.max_bytes,
        entries: policy.max_entries,
    };
    let mut submissions = Vec::new();
    for cfg in selected.context("missing TLA configuration selection")? {
        let resolved = cfg.resolved_settings(job);
        let identity = policy
            .identity(resolved.engine)
            .context("host has no engine identity configured for the selected checker")?;
        let cfg_bytes = fs::read(dir.join(cfg.name()))
            .with_context(|| format!("configuration {}", cfg.name()))?;
        let contents = wrq_core::collect_tla_with_extra(
            &dir,
            &job.extends,
            &cfg_bytes,
            &resolved.extra_files,
            limits,
        )?;
        ensure!(
            contents
                .files()
                .iter()
                .any(|f| f.path == format!("model/{}.tla", job.spec)),
            "spec module {}.tla is not in the model directory",
            job.spec
        );
        let identity_options = resolved.identity_options(&job.tlc_opts);
        let id = wrq_core::tla_id(&wrq_core::tla_manifest(
            &job.spec,
            &contents,
            &identity_options,
            &identity,
        ));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&contents.tarball()?)?;
        let bytes = encoder.finish()?;
        let cap = transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?;
        ensure!(
            bytes.len() as u64 <= cap,
            "archive exceeds compressed size cap ({cap} bytes)"
        );
        submissions.push(Submission {
            id,
            source: source.clone(),
            job_file: text.to_owned(),
            name: name.to_owned(),
            args: vec![],
            archive: STANDARD.encode(bytes),
            lease: foreground.then(|| uuid::Uuid::new_v4().simple().to_string()),
            lease_window_ms: None,
            rerun_on_loss: job.rerun_on_loss,
            critical: args.critical,
            tla: Some(TlaInput {
                configuration: cfg.name().into(),
                size: args.size,
                identity,
            }),
        });
    }
    Ok(submissions)
}
