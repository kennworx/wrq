//! The build thread prepares inputs and reconciles publication; only the loop writes its ledger.
use crate::{
    Coordinator, Job, Source, SqliteStore, Submission, VersionBuild, VersionBuildQueue,
    VersionBuilder,
};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::{
    fs,
    io::{ErrorKind, Read},
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};
use wrq_core::{BuildQuota, UpdateConfig};

pub(crate) const SOURCE: &str = "wrq-source.tar";
const STAGING: &str = "version-fetch-staging";

pub(crate) fn trusted_input(root: &Path, job: &Job) -> bool {
    job.id.starts_with(crate::version_build::PREFIX)
        && job.tree == root.join("archives").join(&job.id)
}
type Decision = Box<dyn FnOnce(&mut Coordinator<SqliteStore>, &BuildQuota) + Send>;
type Prepare = dyn Fn(&str, &VersionBuild, &Path, &AtomicBool, Option<&UpdateConfig>) -> Result<Submission>
    + Send;

pub(crate) type BuildStore = Arc<Mutex<Option<SqliteStore>>>;

pub(crate) struct Builds {
    receive: mpsc::Receiver<Decision>,
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<Result<()>>,
}

impl Builds {
    pub(crate) fn start(
        root: &Path,
        database: BuildStore,
        prepare: impl Fn(&str, &VersionBuild, &Path, &AtomicBool, Option<&UpdateConfig>) -> Result<Submission>
            + Send
            + 'static,
    ) -> Self {
        let (send, receive) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (root, halted) = (root.to_path_buf(), Arc::clone(&stop));
        let thread = wrq_runner::spawn_named("version-build", move || {
            let mut database = database
                .lock()
                .map_err(|_| anyhow::anyhow!("version build store poisoned"))?;
            if database.is_none() {
                *database = Some(SqliteStore::open_version_build(&root.join("state.sqlite"))?);
            }
            let store = database.as_ref().context("missing version build store")?;
            let staging = root.join(STAGING);
            if staging.try_exists()? {
                fs::remove_dir_all(staging)?;
            }
            VersionBuildQueue::new(store, &root).reconcile(&mut Local {
                root: &root,
                send,
                stop: &halted,
                prepare: &prepare,
            })
        });
        Self {
            receive,
            stop,
            thread,
        }
    }

    pub(crate) fn process(
        &mut self,
        coordinator: &mut Coordinator<SqliteStore>,
        quota: &BuildQuota,
    ) {
        if let Ok(decision) = self.receive.try_recv() {
            decision(coordinator, quota);
        }
    }

    pub(crate) fn finished(&self) -> bool {
        self.thread.is_finished()
    }

    pub(crate) fn finish(self) -> Result<()> {
        self.stop.store(true, Ordering::Relaxed);
        drop(self.receive);
        self.thread
            .join()
            .map_err(|_| anyhow::anyhow!("runner version build thread panicked"))?
    }
}

struct Local<'a> {
    root: &'a Path,
    send: mpsc::Sender<Decision>,
    stop: &'a AtomicBool,
    prepare: &'a Prepare,
}

impl Local<'_> {
    fn decide<T: Send + 'static>(
        &self,
        decision: impl FnOnce(&mut Coordinator<SqliteStore>, &BuildQuota) -> T + Send + 'static,
    ) -> Result<T> {
        let (reply, receive) = mpsc::channel();
        self.send
            .send(Box::new(move |coordinator, quota| {
                let _reply = reply.send(decision(coordinator, quota));
            }))
            .map_err(|_| anyhow::anyhow!("runner version submission stopped"))?;
        Ok(receive.recv()?)
    }
}

impl VersionBuilder for Local<'_> {
    fn ensure_job(&mut self, id: &str, build: &VersionBuild) -> Result<Job> {
        let lookup = id.to_owned();
        // Take the config at the replay decision, not when the build poll was spawned.
        let (job, update) = self.decide(move |coordinator, _| {
            (
                coordinator.state.jobs.get(&lookup).cloned(),
                coordinator.state.ledger.config().update.clone(),
            )
        })?;
        if let Some(config) = update
            .as_ref()
            .filter(|u| u.source == wrq_core::UpdateSource::GithubRelease)
        {
            return crate::github_release::stage_release_candidate(self.root, id, build, config)
                .map_err(|error| anyhow::Error::new(SourceFailure::from_msg(error.to_string())));
        }
        if let Some(job) = job {
            ensure!(
                trusted_input(self.root, &job) && job.args == build.args(),
                crate::version_history::PublicationConflict(
                    "job ID occupied by a different submission".into()
                )
            );
            return Ok(job);
        }
        let staging = self.root.join(STAGING);
        fs::create_dir_all(&staging)?;
        let stage = tempfile::tempdir_in(staging)?;
        let submission = (self.prepare)(id, build, stage.path(), self.stop, update.as_ref())?;
        self.decide(move |coordinator, quota| {
            commit(coordinator, quota, stage.path(), &submission)
        })?
    }
}

fn commit(
    coordinator: &mut Coordinator<SqliteStore>,
    quota: &BuildQuota,
    staged: &Path,
    submission: &Submission,
) -> Result<Job> {
    let archives = coordinator.root.join("archives");
    fs::create_dir_all(&archives)?;
    let tree = archives.join(&submission.id);
    if tree.try_exists()? {
        fs::remove_dir_all(&tree)?; // No job references this tree: replay after a failed save.
    }
    fs::rename(staged, &tree)?;
    let ledger = coordinator.state.ledger.clone();
    let previous = coordinator.state.jobs.checkpoint(&submission.id);
    let result = coordinator
        .submit_input(
            submission,
            crate::service::now(),
            crate::submit::Intake::Local(tree, quota),
        )
        .and_then(|(job, _)| {
            coordinator
                .store
                .save_as(&coordinator.state, "runner version build")?;
            Ok(job)
        });
    if result.is_ok() {
        coordinator.revision += 1;
    } else {
        coordinator.state.ledger = ledger;
        coordinator
            .state
            .jobs
            .restore(submission.id.clone(), previous);
    }
    result
}

pub(crate) fn prepare(
    id: &str,
    build: &VersionBuild,
    tree: &Path,
    stop: &AtomicBool,
    git: &Path,
    config: Option<&UpdateConfig>,
) -> Result<Submission> {
    let [repository, branch, commit, _] = build.args();
    let authorization = fetch_header(config, repository, branch)?;
    let bare = tempfile::tempdir_in(tree.parent().context("missing source staging parent")?)?;
    let command = || {
        let mut command = Command::new(git);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https")
            .env("GIT_DIR", bare.path());
        command
    };
    git_step(
        command().args(["init", "--bare", "--template="]),
        stop,
        "init failed",
    )?;
    let branch_ref = format!("refs/heads/{branch}");
    git_step(
        command().arg("check-ref-format").arg(&branch_ref),
        stop,
        "validate branch failed",
    )?;
    git_step(
        command()
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("http.{repository}.extraHeader"))
            .env("GIT_CONFIG_VALUE_0", authorization)
            .args([
                "-c",
                "http.followRedirects=false",
                "fetch",
                "--no-tags",
                "--",
                repository,
                &branch_ref,
            ]),
        stop,
        "fetch failed",
    )?;
    git_step(
        command().args(["merge-base", "--is-ancestor", commit, "FETCH_HEAD"]),
        stop,
        "verify commit failed",
    )?;
    git_step(
        command()
            .args(["archive", "-o"])
            .arg(tree.join(SOURCE))
            .arg(commit),
        stop,
        "archive failed",
    )?;
    fs::create_dir_all(tree.join("docker.compose"))?;
    fs::create_dir_all(tree.join("docker/job-image"))?;
    fs::create_dir_all(tree.join("just/scripts"))?;
    macro_rules! recipe {
        ($path:literal) => {
            fs::write(
                tree.join($path),
                include_str!(concat!("../../../../", $path)),
            )?
        };
    }
    recipe!("docker.compose/runner-version.yml");
    recipe!("docker.compose/runner-version.Dockerfile");
    recipe!("docker/job-image/wrq-tools-install");
    recipe!("docker/job-image/wrq-tools-env");
    recipe!("just/scripts/runner-version-build.sh");
    recipe!("just/scripts/runner-version-manifest.sh");
    Ok(Submission {
        id: id.into(),
        source: Source {
            project: "wrq".into(),
            worktree: "wrq/runner-version".into(),
            agent: None,
            branch: Some(branch.into()),
            repository: Some(repository.into()),
            owner: None,
        },
        job_file: include_str!("../../../../.wrq.toml").into(),
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        name: "runner-version".into(),
        args: build.args().map(str::to_owned).into(),
        archive: String::new(),
        lease: None,
        lease_window_ms: None,
        tla: None,
        expect_source_sha256: None,
    })
}

fn fetch_header(config: Option<&UpdateConfig>, repository: &str, branch: &str) -> Result<String> {
    const MAX_BYTES: u64 = 4096;
    let config = config.ok_or_else(|| SourceFailure::from_msg("[update] is not configured"))?;
    ensure!(
        config.repository == repository,
        SourceFailure::from_msg("build repository does not match [update].repository")
    );
    ensure!(
        config.branch == branch,
        SourceFailure::from_msg("build branch does not match [update].branch")
    );
    let path = config
        .fetch_token_file
        .as_ref()
        .ok_or_else(|| SourceFailure::from_msg("[update].fetch_token_file is not configured"))?;
    // Refuse special files without waiting for a writer to open a FIFO.
    let unreadable = || SourceFailure::from_msg("[update].fetch_token_file cannot be read");
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                SourceFailure::from_msg("[update].fetch_token_file is missing")
            } else {
                unreadable()
            }
        })?;
    ensure!(
        file.metadata().map_err(|_error| unreadable())?.is_file(),
        SourceFailure::from_msg("[update].fetch_token_file is not a regular file")
    );
    let mut value = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut value)
        .map_err(|_error| unreadable())?;
    ensure!(
        value.len() as u64 <= MAX_BYTES,
        SourceFailure::from_msg("[update].fetch_token_file exceeds 4096 bytes")
    );
    let value = value.trim_end_matches(['\r', '\n']);
    ensure!(
        !value.is_empty(),
        SourceFailure::from_msg("[update].fetch_token_file is empty")
    );
    ensure!(
        value.bytes().all(|byte| byte.is_ascii_graphic())
            && value
                .split_once(':')
                .is_some_and(|(user, token)| !user.is_empty() && !token.is_empty()),
        SourceFailure::from_msg("[update].fetch_token_file must contain username:token")
    );
    Ok(format!("Authorization: Basic {}", STANDARD.encode(value)))
}

#[derive(Debug, thiserror::Error)]
#[error("runner version source: {0}")]
pub(crate) struct SourceFailure(std::borrow::Cow<'static, str>);

impl SourceFailure {
    pub(crate) fn from_msg(msg: impl Into<std::borrow::Cow<'static, str>>) -> Self {
        Self(msg.into())
    }
}

#[expect(
    unsafe_code,
    reason = "kill only the process group made for this fetch step"
)]
fn git_step(command: &mut Command, stop: &AtomicBool, step: &'static str) -> Result<()> {
    let mut child = command
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_err| SourceFailure::from_msg(step))?;
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|_err| SourceFailure::from_msg(step))?
        {
            ensure!(status.success(), SourceFailure::from_msg(step));
            return Ok(());
        }
        if stop.load(Ordering::Relaxed) {
            if let Ok(pid) = i32::try_from(child.id()) {
                // SAFETY: the child is unreaped; its PID identifies our private process group.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            child.wait()?;
            anyhow::bail!("runner version fetch stopped");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
#[path = "tests/version_build_service_tests.rs"]
pub(crate) mod tests;
