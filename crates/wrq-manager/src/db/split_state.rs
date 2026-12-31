//! Offline preparation only: no service, Docker operation or change to the input snapshot.
use crate::{SqliteStore, State, Store};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Command,
};
use wrq_core::{JobFile, JobKind, Kind, Ledger, Pool};
use wrq_runner::Phase;

const MARKER: &str = "split-state";

/// Prepare `output/coordinator` and `output/runner` from an offline snapshot. Retain the
/// runner's host label and runtime mounts. Use the output only after success and `output/READY`.
pub fn split_state(source: &Path, output: &Path, pool_config: &Path, host: &str) -> Result<()> {
    let mut pool = crate::pool_config::read_pool(pool_config, false)?.pool;
    let source = source
        .canonicalize()
        .context("open offline input snapshot")?;
    let output = output_path(&source, output)?;
    ensure!(
        pool.hosts.contains_key(host),
        "host {host} is not in the pool"
    );
    let _lock = if source.join("coordinator.lock").try_exists()? {
        let file = fs::File::open(source.join("coordinator.lock"))?;
        fs2::FileExt::try_lock_shared(&file)
            .context("stop the service before taking the input snapshot")?;
        Some(file)
    } else {
        None
    };
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&output)
        .context("create a new output directory")?;
    let coordinator = output.join("coordinator");
    let runner = output.join("runner");
    copy_snapshot(&source, &coordinator, &runner)?;
    let mut store = SqliteStore::open(&coordinator.join("state.sqlite"))?;
    let mut state = store.load()?.context("combined snapshot has no ledger")?;
    convert(&mut state, &mut pool, host, &coordinator)?;
    validate_runner(&state, &runner, host)?;
    state.pool = Some(pool);
    store.save(&state)?;
    drop(store);
    fs::File::create_new(coordinator.join(MARKER))?;
    sync_output(&output)?;
    fs::File::create_new(output.join("READY"))?.sync_all()?;
    fs::File::open(&output)?.sync_all()?;
    fs::File::open(output.parent().context("output has no parent")?)?.sync_all()?;
    Ok(())
}

pub(crate) fn bind_at_startup<S: Store>(c: &mut crate::Manager<S>, pool: &Pool) -> Result<()> {
    if !c.root.join(MARKER).try_exists()? {
        return Ok(());
    }
    ensure!(
        !crate::runner_image_fence::enabled() || !c.state.jobs.values().any(|job| {
            job.phase == Phase::Queued && pool.hosts.keys().all(|host| !c.pool_fence.allows(job, host))
        }),
        "split queue has no image reservations; unset WRQ_IMAGE_FENCE_DIR on coordinator and runners and keep image pruning off until imported jobs finish"
    );
    c.root = c.root.canonicalize()?;
    for job in c
        .state
        .jobs
        .values_mut()
        .filter(|job| job.tree.starts_with("archives"))
    {
        job.tree = c.root.join(&job.tree);
        c.unsaved = true;
    }
    Ok(())
}

fn sync_output(output: &Path) -> Result<()> {
    ensure!(
        Command::new("sync")
            .arg("-f")
            .arg(output)
            .status()?
            .success(),
        "could not sync split output"
    );
    Ok(())
}

fn validate_runner(state: &State, runner: &Path, host: &str) -> Result<()> {
    let attempts = runner.join("attempts");
    let instance = wrq_runner::read_instance(&attempts)?;
    for job in state
        .jobs
        .values()
        .filter(|job| matches!(job.phase, Phase::Running | Phase::Stopping))
    {
        let id = job.attempt_id();
        ensure!(
            Path::new(&id).file_name() == Some(OsStr::new(&id)),
            "invalid attempt id {id}"
        );
        let attempt = wrq_runner::read_attempt_readonly(&attempts, &id)?.with_context(|| {
            format!(
                "missing saved attempt {id}; settle in-flight starts before taking the snapshot"
            )
        })?;
        ensure!(
            attempt.id == id && attempt.host == host,
            "saved attempt {id} does not match the runner host or attempt id"
        );
        ensure!(instance.is_some(), "missing runner instance identity");
    }
    Ok(())
}

fn output_path(source: &Path, output: &Path) -> Result<PathBuf> {
    let name = output
        .file_name()
        .context("output directory must have a name")?;
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = parent.canonicalize()?;
    ensure!(
        !parent.starts_with(source),
        "output must be outside the input snapshot"
    );
    Ok(parent.join(name))
}

fn copy_snapshot(source: &Path, coordinator: &Path, runner: &Path) -> Result<()> {
    fs::create_dir(coordinator)?;
    fs::create_dir(runner)?;
    ensure!(
        copy_if_present(source, coordinator, "state.sqlite", false)?,
        "missing state.sqlite in input snapshot"
    );
    copy_if_present(source, coordinator, crate::sample_store::FILE, false)?;
    for name in ["state.sqlite", crate::sample_store::FILE] {
        for suffix in ["-wal", "-shm", "-journal"] {
            copy_if_present(source, coordinator, &format!("{name}{suffix}"), false)?;
        }
    }
    copy_if_present(source, coordinator, "archives", true)?;
    copy_if_present(
        source,
        coordinator,
        crate::forgejo_job::REGISTRATION_SNAPSHOTS,
        true,
    )?;
    for name in ["attempts", "archives", "versions"] {
        copy_if_present(source, runner, name, true)?;
    }
    let samples = coordinator.join(crate::sample_store::FILE);
    if samples.try_exists()? {
        crate::sample_store::SqliteSampleStore::validate_copy(&samples)?;
    }
    Ok(())
}

fn copy_if_present(source: &Path, target: &Path, name: &str, directory: bool) -> Result<bool> {
    let path = source.join(name);
    let kind = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        if directory {
            kind.is_dir()
        } else {
            kind.is_file()
        },
        "unexpected file type for {}",
        path.display()
    );
    // Preserve links within the copied trees without sharing inodes with the source.
    let copied = Command::new("cp")
        .arg("-a")
        .arg(&path)
        .arg(target)
        .status()?;
    ensure!(copied.success(), "could not copy {}", path.display());
    Ok(true)
}

fn convert(state: &mut State, pool: &mut Pool, host: &str, copied: &Path) -> Result<()> {
    ensure!(state.pool.is_none(), "input snapshot is already a pool");
    state.assign_legacy_ci();
    state.restore_waiting_metadata();
    let platform = pool
        .hosts
        .get(host)
        .context("missing runner host")?
        .platform
        .clone();
    pool.import_combined_queue(&mut state.ledger, |waiting| {
        let id = &waiting.request.id;
        let job = state
            .jobs
            .get_mut(&id.to_string())
            .context("waiting entry without a job")?;
        ensure!(
            job.phase == Phase::Queued,
            "waiting entry {id} is not queued"
        );
        if job.is_ci() {
            job.host.get_or_insert_with(|| host.into());
        }
        job.size = job.size.or(waiting.request.size);
        describe(waiting, job, &platform, state.legacy_ci.name())
    })?;
    for job in state.jobs.values_mut() {
        locate_job(job, host, copied)?;
    }
    let target = pool.hosts.get_mut(host).context("missing runner host")?;
    let config = state.ledger.config();
    let next = target.ledger.config();
    ensure!(
        [wrq_core::Side::General, wrq_core::Side::Tla]
            .into_iter()
            .all(|side| config.home(side) == next.home(side)),
        "runner CPU layout differs from the combined ledger"
    );
    crate::reload::validate_host_launch_cpus(state, &state.ledger, next, Some(host))?;
    let empty = Ledger::new(config.clone());
    target.ledger = std::mem::replace(&mut state.ledger, empty);
    Ok(())
}

fn describe(
    waiting: &mut wrq_core::PoolJob,
    job: &crate::Job,
    platform: &str,
    legacy_ci: Option<&str>,
) -> Result<()> {
    let file = JobFile::parse_saved(&job.job_file)?;
    if file.kind(&job.name)? == Kind::Quint {
        waiting.request.kind = JobKind::Quint;
    }
    if let Ok(declared) = file.job(&job.name) {
        waiting.volumes = declared
            .volumes
            .iter()
            .map(|key| crate::pool_config::volume_id(&job.source, key))
            .collect();
        waiting.platforms = job
            .platforms
            .clone()
            .or_else(|| Some(vec![platform.to_owned()]));
    }
    waiting.requires_privileged = !job.privileged_services.is_empty();
    waiting.name = Some(job.name.clone());
    waiting.pinned.clone_from(&job.host);
    waiting.source = Some(job.pool_source(legacy_ci));
    Ok(())
}

fn locate_job(job: &mut crate::Job, host: &str, copied: &Path) -> Result<()> {
    ensure!(
        job.host.as_deref().is_none_or(|name| name == host)
            && job.attempt.as_ref().is_none_or(|a| a.host == host),
        "job {} belongs to a different runner host",
        job.id
    );
    let ci_kind = job.ci_kind_label();
    ensure!(
        !job.is_ci() || !matches!(job.phase, Phase::Running | Phase::Stopping),
        "job {} is an active {ci_kind}; let it finish before splitting",
        job.id
    );
    if job.phase != Phase::Queued {
        job.host = Some(host.to_owned());
    }
    let archive = job
        .tree
        .file_name()
        .filter(|_| job.tree.parent().and_then(Path::file_name) == Some(OsStr::new("archives")));
    if matches!(job.phase, Phase::Queued | Phase::Paused) {
        let name =
            archive.with_context(|| format!("job {} has no retained archive path", job.id))?;
        let tree = copied.join("archives").join(name);
        ensure!(
            tree.is_dir() && tree.with_extension("tar.gz").is_file(),
            "job {} is missing its input archive",
            job.id
        );
    }
    if let Some(name) = archive {
        job.tree = Path::new("archives").join(name);
    }
    Ok(())
}
