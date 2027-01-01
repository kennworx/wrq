use crate::forge_adapter::{
    CiPoller, ForgeAdapter, ForgeLifecycle, ForgePolling, ForgeStartup, Forgejo, Pin, Provisioned,
    Waiting, WaitingJob,
};
use crate::{Job, State};
use anyhow::Result;
use std::time::Duration;
use wrq_core::{Admission, HostConfig, JobId, UnixMillis};
use wrq_runner::{Attempt, Outcome, Phase, RunRequest, Runner, RunnerConfig};

#[tokio::test(start_paused = true)]
async fn cadence_uses_virtual_elapsed_time_and_handles_oversized_intervals() {
    use crate::forge_adapter::{poll_interval_from_secs, PollCadence};
    use wrq_runner::clock::instant;

    let mut cadence = PollCadence::default();
    assert!(cadence.due(instant()));
    cadence.schedule(instant(), Duration::from_secs(1));
    tokio::time::advance(Duration::from_millis(999)).await;
    assert!(!cadence.due(instant()));
    assert_eq!(
        cadence.next_poll_in(instant().into_std(), false),
        Duration::from_millis(1)
    );
    assert_eq!(
        cadence.next_poll_in(instant().into_std(), true),
        Duration::MAX
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(cadence.due(instant()));
    assert_eq!(
        cadence.next_poll_in(instant().into_std(), true),
        Duration::MAX,
        "an overdue poll must wait for completion without a timer"
    );
    assert_eq!(
        cadence.next_poll_in(instant().into_std(), false),
        Duration::ZERO
    );

    let oversized = poll_interval_from_secs(u64::MAX);
    assert_eq!(oversized, Duration::from_millis(u64::MAX));
    cadence.schedule(instant(), oversized);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(!cadence.due(instant()));
    assert_eq!(
        cadence.next_poll_in(instant().into_std(), false),
        oversized.saturating_sub(Duration::from_secs(1))
    );
}

struct FakeForge;

impl ForgeAdapter for FakeForge {
    type Settings = ();
    type PollCredentials = ();
    const NAME: &'static str = "Fake forge";
    const INCOMPLETE_POLL: Option<&'static str> = Some("Fake poll was incomplete");

    fn settings_for(_state: &State, name: Option<&str>) -> Option<(Self::Settings, Option<Pin>)> {
        name.is_none().then_some(((), None))
    }

    fn poll_interval((): &()) -> Duration {
        Duration::from_secs(1)
    }

    fn poll_credentials((): &()) -> Result<()> {
        Ok(())
    }

    fn poll_with_credentials((): &(), (): &()) -> Result<(Waiting, bool)> {
        Ok((
            vec![(
                "team/project".into(),
                WaitingJob {
                    handle: "fake-123".into(),
                    labels: vec![],
                    repo_id: 123,
                    run_id: 456,
                    name: "fake-check".into(),
                    head_sha: None,
                    metadata: None,
                },
            )],
            true,
        ))
    }

    fn provision((): &(), repository: &str, waiting: &WaitingJob) -> Result<Option<Provisioned>> {
        // Reuse the existing durable launch payload as a fixture; no Forgejo config or API is
        // used by the queue. This fake exercises intake, not the runner protocol.
        let config = crate::forgejo_ci_tests::host("http://unused", "/t", "/cfg")
            .only_forgejo()
            .unwrap()
            .clone();
        let mut job = Forgejo::provision(&config, repository, waiting)?.unwrap();
        job.id = "fake-job".into();
        job.demand.id = JobId::new(&job.id);
        job.metadata.forge = "fake".into();
        job.source.worktree = format!("fake:{repository}");
        Ok(Some(job))
    }
}

impl ForgeLifecycle for FakeForge {
    fn poller(&self) -> Box<dyn ForgePolling> {
        Box::new(CiPoller::<Self>::default())
    }

    fn start(
        &self,
        _: &Runner,
        job: &Job,
        _: RunRequest<'_>,
        _: &Admission,
        _: crate::forge_adapter::StartFence<'_, '_>,
    ) -> Result<Attempt> {
        anyhow::bail!("fake start for {}", job.id)
    }

    fn read_outcome(
        &self,
        _: &State,
        _: &Job,
        mut attempt: Attempt,
    ) -> std::thread::JoinHandle<Result<Attempt>> {
        std::thread::spawn(move || {
            attempt.outcome = Some(Outcome::Failed(42));
            Ok(attempt)
        })
    }

    fn cancel_queued(&self, state: &mut State, id: &JobId) {
        state.withdraw(id);
    }

    fn cancel_running(&self, job: &mut Job, now: u64) {
        Forgejo.cancel_running(job, now);
        job.manager_note = Some("fake cancellation".into());
    }
}

// r[verify ci.priority-labels]
#[test]
fn forgejo_background_label_lowers_only_the_labelled_job() {
    let config = crate::forgejo_ci_tests::host("http://unused", "/t", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    let mut job = FakeForge::poll(&()).unwrap().0.remove(0).1;
    let provision = |job: &WaitingJob| {
        Forgejo::provision(&config, "sergey/wrq", job)
            .unwrap()
            .unwrap()
    };
    assert_eq!(provision(&job).demand.priority, Some(config.priority));
    job.labels.push("priority-low".into());
    let background = provision(&job);
    assert_eq!(
        background.demand.priority,
        Some(crate::forgejo_job::LOW_PRIORITY)
    );
    assert_eq!(
        background.launch.as_ref().unwrap().priority,
        crate::forgejo_job::LOW_PRIORITY
    );
    assert!(crate::forgejo_job::connection_labels(&config)
        .contains(&format!("priority-low:docker://{}", config.job_image)));
}

// r[verify ci.freeze-opt-in]
#[test]
fn existing_freeze_ready_routing_label_does_not_opt_in_to_freeze() {
    let mut config = crate::forgejo_ci_tests::host("http://unused", "/t", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    config.job_label = Some("freeze-ready".into());
    let mut job = FakeForge::poll(&()).unwrap().0.remove(0).1;
    job.labels = vec!["freeze-ready".into()];
    let provisioned = Forgejo::provision(&config, "sergey/wrq", &job)
        .unwrap()
        .unwrap();
    assert!(!provisioned.freeze_ready);
    let label = format!("freeze-ready:docker://{}", config.job_image);
    assert_eq!(
        crate::forgejo_job::connection_labels(&config)
            .iter()
            .filter(|offered| **offered == label)
            .count(),
        1
    );
}

#[test]
fn prefixed_freeze_ready_routing_label_stays_distinct_from_opt_in() {
    let mut config = crate::forgejo_ci_tests::host("http://unused", "/t", "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    config.job_label = Some("freeze-ready-linux".into());
    let mut job = FakeForge::poll(&()).unwrap().0.remove(0).1;
    job.labels = vec!["freeze-ready-linux".into()];
    let provision = |job: &WaitingJob| {
        Forgejo::provision(&config, "sergey/wrq", job)
            .unwrap()
            .unwrap()
    };
    assert!(!provision(&job).freeze_ready);
    job.labels.push("freeze-ready".into());
    assert!(provision(&job).freeze_ready);
}

#[test]
fn fake_forge_uses_the_same_durable_queueing_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = HostConfig::parse(
        "[cpus]\ngeneral = [0,1,2,3]\ntla = []\n[memory]\ntotal = \"20GiB\"\nreserve = \"1GiB\"\n",
    )
    .unwrap();
    let open = || {
        crate::update_startup::open_at(
            dir.path(),
            "test",
            &RunnerConfig::default(),
            ForgeStartup {
                config: config.clone(),
                forge: &FakeForge,
            },
            120_000,
            None,
            None,
        )
        .unwrap()
        .coordinator
    };
    let mut coordinator = open();
    let mut poller = coordinator.forge.poller();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !coordinator.state.jobs.contains_key("fake-job") {
        assert!(
            std::time::Instant::now() < deadline,
            "selected forge did not queue a job"
        );
        poller.step(&mut coordinator, 1);
        std::thread::yield_now();
    }
    poller.finish();
    let (waiting, complete) = FakeForge::poll(&()).unwrap();
    drop(coordinator);
    let mut coordinator = open();
    let job = &coordinator.state.jobs["fake-job"];
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(job.name, "fake-check");
    assert_eq!(job.source.worktree, "fake:team/project");
    assert_eq!(job.forgejo.as_ref().unwrap().forge, "fake");
    assert!(coordinator
        .apply_named_ci_poll::<FakeForge>(
            None,
            &waiting,
            complete,
            UnixMillis::from_millis(2),
            Duration::from_millis(100),
        )
        .unwrap()
        .is_none());
    assert_eq!(coordinator.state.jobs.len(), 1);
    let mut running = coordinator.state.jobs["fake-job"].clone();
    running.id = "running-ci".into();
    running.phase = Phase::Running;
    let admission = coordinator.state.ledger.clone().admit_all().remove(0);
    let _engine = wrq_runner::MockEngine::install();
    let runner = Runner::open(dir.path().join("runner"), RunnerConfig::default()).unwrap();
    let start = crate::service::start_job(
        coordinator.forge,
        &runner,
        &coordinator.state.jobs["fake-job"],
        &admission,
        None,
        None,
        None,
    );
    assert_eq!(start.unwrap_err().to_string(), "fake start for fake-job");
    coordinator.state.jobs.insert(running.id.clone(), running);
    assert!(coordinator.cancel("running-ci", 3).unwrap());
    assert!(!coordinator.cancel("running-ci", 4).unwrap());
    let stopping = &coordinator.state.jobs["running-ci"];
    assert_eq!(stopping.phase, Phase::Stopping);
    assert_eq!(stopping.stopping_ms, Some(3));
    assert_eq!(stopping.manager_note.as_deref(), Some("fake cancellation"));
    coordinator
        .apply_named_ci_poll::<FakeForge>(
            None,
            &[],
            complete,
            UnixMillis::from_millis(5),
            Duration::from_millis(100),
        )
        .unwrap();
    assert_eq!(
        coordinator.state.jobs["fake-job"].outcome,
        Some(Outcome::Cancelled)
    );
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.cleaned = true;
    coordinator
        .receive_observation("running-ci", Ok(attempt), false)
        .unwrap();
    let settled = coordinator
        .forgejo_ends
        .remove("running-ci")
        .unwrap()
        .join()
        .unwrap()
        .unwrap();
    assert_eq!(settled.outcome, Some(Outcome::Failed(42)));
}
