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
            no_cache: args.no_cache,
            tla: Some(TlaInput {
                configuration: model.into(),
                size: args.size,
                identity,
            }),
            expect_source_sha256: None,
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
        let archive = compress_tla_archive(&contents)?;
        submissions.push(Submission {
            id,
            source: source.clone(),
            job_file: text.to_owned(),
            name: name.to_owned(),
            args: vec![],
            archive,
            lease: foreground.then(|| uuid::Uuid::new_v4().simple().to_string()),
            lease_window_ms: None,
            rerun_on_loss: job.rerun_on_loss,
            critical: args.critical,
            no_cache: args.no_cache,
            tla: Some(TlaInput {
                configuration: cfg.name().into(),
                size: args.size,
                identity,
            }),
            expect_source_sha256: None,
        });
    }
    Ok(submissions)
}

fn compress_tla_archive(contents: &wrq_core::TlaContents) -> Result<String> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball()?)?;
    let bytes = encoder.finish()?;
    let cap = transport::number("WRQ_ARCHIVE_CAP", 64 * 1024 * 1024)?;
    ensure!(
        bytes.len() as u64 <= cap,
        "archive exceeds compressed size cap ({cap} bytes)"
    );
    Ok(STANDARD.encode(bytes))
}

fn synthesize_check_job_file(
    args: &crate::cli::TlaCheckArgs,
    spec_name: &str,
    cfg_name: &str,
    model_dir: &Path,
) -> Result<String> {
    let canonical_dir = fs::canonicalize(model_dir).ok();
    let mut extra_files = Vec::new();
    for path in &args.extra_files {
        let stripped = path
            .strip_prefix(model_dir)
            .ok()
            .or_else(|| {
                canonical_dir
                    .as_deref()
                    .and_then(|dir| path.strip_prefix(dir).ok())
            })
            .unwrap_or(path);
        let rel = stripped.strip_prefix(".").unwrap_or(stripped);
        extra_files.push(
            rel.to_str()
                .context("extra-file path must be valid UTF-8")?
                .to_owned(),
        );
    }
    let mut env_table = toml::map::Map::new();
    for item in &args.env {
        let (key, val) = item
            .split_once('=')
            .with_context(|| format!("--env entry {item:?} must be KEY=VAL"))?;
        env_table.insert(key.to_owned(), toml::Value::String(val.to_owned()));
    }
    let mut job_table = toml::map::Map::new();
    job_table.insert("kind".into(), toml::Value::String("tla".into()));
    job_table.insert("spec".into(), toml::Value::String(spec_name.to_owned()));
    job_table.insert(
        "cfgs".into(),
        toml::Value::Array(vec![toml::Value::String(cfg_name.to_owned())]),
    );
    if let Some(engine) = args.engine {
        let name = match engine {
            wrq_core::Engine::Tlx => "tlx",
            wrq_core::Engine::Tlc => "tlc",
        };
        job_table.insert("engine".into(), toml::Value::String(name.into()));
    }
    if let Some(size) = args.size {
        let name = match size {
            wrq_core::Size::Small => "small",
            wrq_core::Size::Medium => "medium",
            wrq_core::Size::Big => "big",
        };
        job_table.insert("size".into(), toml::Value::String(name.into()));
    }
    if let Some(timeout) = args.timeout {
        job_table.insert(
            "timeout".into(),
            toml::Value::String(format!("{}s", timeout.duration().as_secs())),
        );
    }
    if !extra_files.is_empty() {
        job_table.insert(
            "extra_files".into(),
            toml::Value::Array(extra_files.into_iter().map(toml::Value::String).collect()),
        );
    }
    if !env_table.is_empty() {
        job_table.insert("env".into(), toml::Value::Table(env_table));
    }
    let mut jobs = toml::map::Map::new();
    jobs.insert("check".into(), toml::Value::Table(job_table));
    let mut root_table = toml::map::Map::new();
    root_table.insert("jobs".into(), toml::Value::Table(jobs));
    Ok(toml::to_string(&toml::Value::Table(root_table))?)
}

/// Package a standalone `wrq tla check <Spec.tla> <Cfg.cfg>` submission without a `.wrq.toml`.
pub(crate) fn prepare_check(
    args: &crate::cli::TlaCheckArgs,
    source: &Source,
) -> Result<Submission> {
    ensure!(
        args.spec.extension().is_some_and(|ext| ext == "tla"),
        "spec must name a .tla file: {}",
        args.spec.display()
    );
    let spec_name = args
        .spec
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .context("spec filename must be valid UTF-8")?
        .to_owned();
    let model_dir = args
        .spec
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let cfg_bytes =
        fs::read(&args.cfg).with_context(|| format!("configuration {}", args.cfg.display()))?;
    let cfg_name = args
        .cfg
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|s| !s.is_empty())
        .context("cfg filename must be valid UTF-8")?
        .to_owned();
    let text = synthesize_check_job_file(args, &spec_name, &cfg_name, model_dir)?;
    let file = JobFile::parse(&text)?;
    let job = file.tla("check")?.context("missing TLA declaration")?;
    let resolved = job
        .cfgs
        .first()
        .context("missing TLA configuration")?
        .resolved_settings(job);
    let policy = transport::call(&Request::new("capabilities"))?
        .tla_policy
        .context("host does not advertise TLA engine identities")?;
    let identity = policy
        .identity(resolved.engine)
        .context("host has no engine identity configured for the selected checker")?;
    let limits = TlaLimits {
        bytes: policy.max_bytes,
        entries: policy.max_entries,
    };
    let contents = wrq_core::collect_tla_with_extra(
        model_dir,
        &[],
        &cfg_bytes,
        &resolved.extra_files,
        limits,
    )?;
    ensure!(
        contents
            .files()
            .iter()
            .any(|f| f.path == format!("model/{spec_name}.tla")),
        "spec module {spec_name}.tla is not in the model directory"
    );
    let identity_options = resolved.identity_options(&job.tlc_opts);
    let id = wrq_core::tla_id(&wrq_core::tla_manifest(
        &spec_name,
        &contents,
        &identity_options,
        &identity,
    ));
    let archive = compress_tla_archive(&contents)?;
    Ok(Submission {
        id,
        source: source.clone(),
        job_file: text,
        name: "check".into(),
        args: vec![],
        archive,
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: args.no_cache,
        tla: Some(TlaInput {
            configuration: cfg_name,
            size: args.size,
            identity,
        }),
        expect_source_sha256: None,
    })
}
