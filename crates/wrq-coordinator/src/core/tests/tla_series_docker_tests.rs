//! A fake TLA engine run through the real runner and coordinator on the fake Docker stores its
//! level series. The supervisor just built runs as the container's host process, and the fake
//! fails the test if the runner leaves anything behind.
use crate::level_facts::LEVEL_CAP;
use crate::tla_service_tests::{config, model_submission, open};
use crate::{Coordinator, Request, SqliteStore, Store};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};
use wrq_core::JobFile;
use wrq_runner::{Phase, RunRequest, Runner, RunnerConfig};

#[path = "../../../../wrq-runner/tests/support/supervisor.rs"]
pub(crate) mod supervisor;

/// More levels than the cap, so the store has to merge.
const TEST_LEVEL_CAP: usize = 32;
const LEVELS: u64 = TEST_LEVEL_CAP as u64 + 10;

/// A tlx stand-in: the progress lines the real engine prints (levels, generated and distinct
/// states, queue), the first few at once, then a quiet stretch until the stored heartbeat has
/// recorded the container's memory, then the rest.
const FAKE_TLX: &str = "#!/bin/sh\n\
    level() { echo \"Progress($1) at now: $(($1 * 10)) states generated, $(($1 * 5)) distinct states found, $1 states left on queue.\"; }\n\
    for d in 1 2 3; do level $d; done\n\
    n=0\n\
    while [ ! -f heartbeat-observed ]; do\n\
      [ \"$n\" -lt 600 ] || { echo 'heartbeat marker timed out' >&2; exit 1; }\n\
      sleep 0.05\n\
      n=$((n + 1))\n\
    done\n\
    d=4\n\
    while [ $d -le LEVELS ]; do level $d; d=$((d + 1)); done\n";

/// A submitted and admitted Tiny job whose tree holds the fake engine and the supervisor just
/// built, with everything the test creates on the Docker host labelled for removal.
struct Fixture {
    coordinator: Coordinator<SqliteStore>,
    id: String,
    job: crate::Job,
    admission: wrq_core::Admission,
    expansion: wrq_runner::TlaExpansion,
    runner_config: RunnerConfig,
}

impl Fixture {
    fn start(root: &Path, engine: &str) -> Self {
        let host = format!("series-{}", root.file_name().unwrap().to_string_lossy());
        let runner_config = RunnerConfig {
            host,
            disk_floor: 0,
            supervisor: supervisor::binary(),
            ..RunnerConfig::default()
        };
        let mut coordinator = open(root);
        let mut submit = Request::new("submit");
        submit.submission = Some(model_submission(
            "Tiny",
            include_bytes!("../../../../wrq-runner/tests/fixtures/tla/Tiny.tla"),
            b"INIT Init\nNEXT Next\nINVARIANT Safe\n",
        ));
        let id = submit.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&submit, 1).unwrap();
        let admission = coordinator.state.ledger.admit_next().unwrap();
        let job = coordinator.state.jobs[&id].clone();
        let mut expansion = expand(&job, &admission);
        install_engine(&job.tree, engine);
        engines_in_tree(&mut expansion);
        Self {
            coordinator,
            id,
            job,
            admission,
            expansion,
            runner_config,
        }
    }
}

fn expand(job: &crate::Job, admission: &wrq_core::Admission) -> wrq_runner::TlaExpansion {
    let file = JobFile::parse(&job.job_file).unwrap();
    crate::service::model_expansion(
        job,
        &file,
        job.tla.as_ref().unwrap(),
        admission,
        config().size(wrq_core::Size::Small),
    )
    .unwrap()
}

/// The supervisor's engines are the job tree's, in the place of the image's.
fn engines_in_tree(expansion: &mut wrq_runner::TlaExpansion) {
    let engines = expansion.job.command.last_mut().unwrap();
    assert_eq!(engines, "/opt/wrq");
    *engines = "/job/engines".into();
}

/// The checker installation is a directory of the packaged job: the fake engine and its identity.
fn install_engine(tree: &Path, script: &str) {
    fs::create_dir_all(tree.join("engines")).unwrap();
    fs::write(tree.join("engines/tlx"), script).unwrap();
    fs::set_permissions(tree.join("engines/tlx"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        tree.join("engines/tlx.rev"),
        include_str!("../../../../../just/deps/tlx.rev"),
    )
    .unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture follows the run through a runner restart and a full re-report"
)]
fn docker_fake_engine_run_stores_a_level_series() {
    assert_eq!(LEVEL_CAP, 1000);
    crate::level_facts::TEST_LEVEL_CAP.set(Some(TEST_LEVEL_CAP));
    let docker = wrq_runner::MockEngine::install();
    std::env::set_var("WRQ_HEARTBEAT_INTERVAL_MS", "200");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let cgroup = root.join("supervisor-cgroup");
    fs::create_dir(&cgroup).unwrap();
    fs::write(cgroup.join("memory.current"), "4096\n").unwrap();
    fs::write(cgroup.join("memory.peak"), "8192\n").unwrap();
    std::env::set_var("WRQ_SUPERVISOR_CGROUP_DIR", &cgroup);
    let Fixture {
        mut coordinator,
        id,
        job,
        admission,
        expansion,
        runner_config,
    } = Fixture::start(&root, &FAKE_TLX.replace("LEVELS", &LEVELS.to_string()));
    let request = RunRequest {
        id: &id,
        tree: &job.tree,
        job: &expansion.job,
        cpu_ids: &admission.cpus,
        args: &[],
        project: "fixture",
        worktree: "/fixture",
        owner: None,
        tests_pool: None,
    };
    let mut runner = Runner::new(root.join("attempts"), runner_config.clone()).unwrap();
    let running = runner
        .start_tla(
            request,
            &expansion.compose,
            &expansion.exec,
            job.expectation.as_ref().unwrap(),
        )
        .unwrap();
    coordinator.observed(&id, Ok(running), false).unwrap();

    let attempt = job.attempt_id();
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut restarted = false;
    let mut heartbeat = None;
    loop {
        let mut report = runner.poll(&attempt).unwrap();
        let ended = report.phase == Phase::Ended;
        report.retain_facts_after(coordinator.store.acknowledged(&attempt).unwrap());
        coordinator.observed(&id, Ok(report), false).unwrap();
        let stored = coordinator.store.acknowledged(&attempt).unwrap();
        if ended {
            break;
        }
        // The heartbeat comes in the quiet stretch, before the burst of levels merges it away.
        if heartbeat.is_none() {
            heartbeat = coordinator
                .store
                .levels(&attempt)
                .unwrap()
                .into_iter()
                .map(|(_, record)| record)
                .find(|record| record.kind == "heartbeat");
            if heartbeat.is_some() {
                let containers = docker.docker(&[
                    "ps",
                    "--quiet",
                    "--filter",
                    &format!("label=wrq.host={}", runner_config.host),
                ]);
                assert_eq!(containers.code, 0);
                let container = String::from_utf8(containers.stdout).unwrap();
                let release =
                    docker.docker(&["exec", container.trim(), "touch", "/job/heartbeat-observed"]);
                assert_eq!(release.code, 0, "{}", release.stderr);
            }
        }
        if stored > 0 && !restarted {
            // The runner restarts mid-run and, having lost what the coordinator acknowledged,
            // reports every fact it holds again, twice.
            restarted = true;
            drop(runner);
            runner = Runner::new(root.join("attempts"), runner_config.clone()).unwrap();
            for _ in 0..2 {
                let report = runner.poll(&attempt).unwrap();
                assert!(!report.level_facts.is_empty(), "the restart lost the facts");
                coordinator.observed(&id, Ok(report), false).unwrap();
            }
        }
        assert!(Instant::now() < deadline, "the fake engine run did not end");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    }
    assert!(restarted, "the run ended before the runner could restart");
    // The heartbeat read from the Store holds the last progress and the container's memory.
    let heartbeat = heartbeat.expect("no heartbeat reached the Store before the levels merged");
    assert!(heartbeat.running_ms >= 200, "{heartbeat:?}");
    assert_eq!((heartbeat.counts.depth, heartbeat.counts.distinct), (3, 15));
    assert_eq!(heartbeat.resources.memory_current, Some(4096));
    assert_eq!(heartbeat.resources.memory_peak, Some(8192));
    assert!(
        heartbeat.resources.engine_rss.unwrap_or(0) > 0,
        "{heartbeat:?}"
    );
    assert_eq!(heartbeat.resolution_ms, 10_000);

    let rows = coordinator.store.levels(&attempt).unwrap();
    let series: Vec<_> = rows.iter().map(|(_, record)| record).collect();
    assert!(
        series.len() <= TEST_LEVEL_CAP,
        "{} rows past the cap",
        series.len()
    );
    assert!(
        series.iter().any(|row| row.merged),
        "{LEVELS} levels past the cap of {TEST_LEVEL_CAP} were not merged"
    );
    // In order: sequences, running time and depth never go back, and no level is lost between rows.
    assert!(rows.windows(2).all(|pair| pair[0].0 < pair[1].0));
    assert!(series.windows(2).all(|pair| {
        pair[0].running_ms <= pair[1].running_ms
            && pair[0].to_depth <= pair[1].to_depth
            && pair[1].from_depth <= pair[0].to_depth + 1
    }));
    assert_eq!(series.first().unwrap().from_depth, 1);
    assert_eq!(series.last().unwrap().to_depth, LEVELS);
    // Nothing counted twice after the restart and the repeated reports: the sizes add up to the
    // distinct states of the last level.
    assert_eq!(series.iter().map(|row| row.size).sum::<u64>(), LEVELS * 5);
    // The resolution tlx prints progress at is on every record.
    assert!(series.iter().all(|row| row.resolution_ms == 10_000));
    assert_eq!(
        coordinator.store.acknowledged(&attempt).unwrap(),
        rows.last().unwrap().0
    );

    // The coordinator's report of the run is the stored series, within the cap.
    let status = coordinator.state.jobs[&id].attempt.as_ref().unwrap();
    assert!(status.level_series.len() <= TEST_LEVEL_CAP);
    assert_eq!(status.level_sequence, rows.last().unwrap().0);
    assert_eq!(
        status.level_series.iter().map(|row| row.size).sum::<u64>(),
        LEVELS * 5
    );
}

/// A tlx stand-in that checkpoints after every level, once a second, and counts depths on from a
/// recovered checkpoint (whose manifest holds the depth it was taken at). A fresh run never ends
/// by itself, so the supervisor's cap stops it; a recovered run quickly goes four levels further.
const FAKE_CHECKPOINTING_TLX: &str = "#!/bin/sh\n\
    level() { echo \"Progress($1) at now: $(($1 * 10)) states generated, $(($1 * 5)) distinct states found, $1 states left on queue.\"; }\n\
    d=0\n\
    metadir=state/scratch\n\
    stop=100000\n\
    delay=1\n\
    if [ -f state/recover/checkpoint/MANIFEST ]; then\n\
      d=$(cat state/recover/checkpoint/MANIFEST)\n\
      metadir=state/recover\n\
      stop=$((d + 4))\n\
      delay=0.01\n\
      echo 'Recovery completed.'\n\
    fi\n\
    mkdir -p $metadir/checkpoint\n\
    while [ $d -lt $stop ]; do\n\
      d=$((d + 1))\n\
      level $d\n\
      echo $d > $metadir/manifest.new\n\
      mv $metadir/manifest.new $metadir/checkpoint/MANIFEST\n\
      sleep \"$delay\"\n\
    done\n";

/// Poll the job's current attempt into the coordinator until `done` holds of the job. Each report
/// carries only the facts the coordinator has not acknowledged.
fn follow(
    coordinator: &mut Coordinator<SqliteStore>,
    runner: &Runner,
    id: &str,
    done: impl Fn(&crate::Job) -> bool,
) {
    let attempt = coordinator.state.jobs[id].attempt_id();
    let deadline = Instant::now() + Duration::from_secs(300);
    while !done(&coordinator.state.jobs[id]) {
        let mut report = runner.poll(&attempt).unwrap();
        report.retain_facts_after(coordinator.store.acknowledged(&attempt).unwrap());
        coordinator.observed(id, Ok(report), false).unwrap();
        assert!(Instant::now() < deadline, "the fake engine run did not end");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    }
}

// The three-second cap plus runner startup and resume can exceed five seconds under load.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture follows a run through its pause, its resume and a full re-report"
)]
fn series_continues_across_pause_and_resume() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let Fixture {
        mut coordinator,
        id,
        job,
        admission,
        mut expansion,
        runner_config,
    } = Fixture::start(&root, FAKE_CHECKPOINTING_TLX);
    // The fresh run stops at a three second cap, at the first checkpoint it makes after it.
    expansion.exec.cap_secs = 3;
    expansion.job.timeout = Duration::from_secs(3);
    let runner = Runner::new(root.join("attempts"), runner_config).unwrap();
    let running = runner
        .start_tla(
            RunRequest {
                id: &id,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &admission.cpus,
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            job.expectation.as_ref().unwrap(),
        )
        .unwrap();
    coordinator.observed(&id, Ok(running), false).unwrap();
    let first_attempt = coordinator.state.jobs[&id].attempt_id();
    follow(&mut coordinator, &runner, &id, |job| {
        job.phase == Phase::Paused
    });
    let paused = coordinator.state.jobs[&id]
        .attempt
        .as_ref()
        .unwrap()
        .level_series
        .clone();
    let paused_depth = paused.last().unwrap().to_depth;
    assert!(paused_depth >= 2, "{paused:?}");
    assert!(paused.iter().all(|row| row.kind != "resume"));
    let first_rows = coordinator.store.levels(&first_attempt).unwrap().len();

    // Resume at a larger cap, as `wrq resume --timeout` does, and start it as the service would,
    // with the supervisor just built in the place of the image's.
    let mut resume = Request::new("resume");
    resume.id = Some(id.clone());
    resume.resume = Some(crate::Resume {
        size: None,
        timeout_secs: Some(60),
        memory_mib: None,
    });
    coordinator.handle(&resume, 2).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let resumed = coordinator.state.jobs.get_mut(&id).unwrap();
    resumed.phase = Phase::Running;
    resumed.cpu_ids.clone_from(&admission.cpus);
    let resumed = resumed.clone();
    assert_eq!(resumed.attempt_number, 1);
    let mut expansion = expand(&resumed, &admission);
    expansion.exec.cap_secs = 60;
    expansion.job.timeout = Duration::from_secs(60);
    expansion.exec.prior_running_ms = resumed.prior_running_ms;
    expansion
        .exec
        .prior_levels
        .clone_from(&resumed.prior_level_series);
    engines_in_tree(&mut expansion);
    let second_attempt = resumed.attempt_id();
    let running = runner
        .start_tla_from(
            RunRequest {
                id: &second_attempt,
                tree: &resumed.tree,
                job: &expansion.job,
                cpu_ids: &resumed.cpu_ids,
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            resumed.expectation.as_ref().unwrap(),
            resumed.checkpoint.as_ref(),
        )
        .unwrap();
    coordinator.observed(&id, Ok(running), false).unwrap();
    follow(&mut coordinator, &runner, &id, |job| {
        job.phase == Phase::Ended
    });
    // The runner restarts and reports every fact of the resumed attempt again, twice.
    for _ in 0..2 {
        let report = runner.poll(&second_attempt).unwrap();
        assert!(!report.level_facts.is_empty(), "the restart lost the facts");
        coordinator.observed(&id, Ok(report), false).unwrap();
    }

    let status = coordinator.state.jobs[&id].attempt.as_ref().unwrap();
    let series = &status.level_series;
    // One series: the paused part untouched, then one resume marker, then the resumed part.
    assert_eq!(series[..paused.len()], paused[..]);
    let marks: Vec<_> = series
        .iter()
        .enumerate()
        .filter(|(_, row)| row.kind == "resume")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(marks, [paused.len()], "{series:?}");
    assert_eq!(series.iter().map(|row| row.resumes).sum::<u64>(), 1);
    // Running time never goes back across the join; it counts on from where the pause stopped.
    assert!(series
        .windows(2)
        .all(|p| p[0].running_ms <= p[1].running_ms));
    assert!(series[paused.len()].running_ms >= paused.last().unwrap().running_ms);
    assert!(series[paused.len()].running_ms >= 3_000, "{series:?}");
    // Every level once, in order, with no repeat of a depth: the resumed levels start after the
    // paused ones and the sizes add up to the last level's distinct states.
    let levels: Vec<_> = series.iter().filter(|row| row.kind == "level").collect();
    assert!(levels
        .windows(2)
        .all(|p| p[1].from_depth == p[0].to_depth + 1));
    assert_eq!(levels.first().unwrap().from_depth, 1);
    let last_depth = levels.last().unwrap().to_depth;
    assert!(last_depth > paused_depth, "{series:?}");
    assert_eq!(
        levels.iter().map(|row| row.size).sum::<u64>(),
        last_depth * 5
    );
    assert!(series
        .iter()
        .all(|row| row.resolution_ms == 10_000 && !row.coarse));
    // The Store holds each attempt's facts under that attempt's own sequence, from 1 without a
    // gap or a repeat; the first attempt's rows were not touched by the resume.
    assert_eq!(
        coordinator.store.levels(&first_attempt).unwrap().len(),
        first_rows
    );
    for attempt in [&first_attempt, &second_attempt] {
        let sequences: Vec<_> = coordinator
            .store
            .levels(attempt)
            .unwrap()
            .into_iter()
            .map(|(sequence, _)| sequence)
            .collect();
        let count = u64::try_from(sequences.len()).unwrap();
        assert_eq!(sequences, (1..=count).collect::<Vec<_>>());
        assert_eq!(coordinator.store.acknowledged(attempt).unwrap(), count);
    }
    assert_eq!(
        series.len(),
        first_rows + coordinator.store.levels(&second_attempt).unwrap().len()
    );
}

/// A tlx stand-in that reports four levels at once and ends with `exit_code`: 0 is a finished
/// check, 1 a crash the coordinator records as an error, which is not a cacheable result.
fn quick_tlx(exit_code: i32) -> String {
    format!(
        "#!/bin/sh\n\
        level() {{ echo \"Progress($1) at now: $(($1 * 10)) states generated, $(($1 * 5)) distinct states found, $1 states left on queue.\"; }}\n\
        for d in 1 2 3 4; do level $d; done\n\
        exit {exit_code}\n"
    )
}

/// Submit the model as `wrq run` would and drive its attempt through the real runner to its end;
/// the run id is the id of that attempt.
fn run_to_the_end(
    coordinator: &mut Coordinator<SqliteStore>,
    runner: &Runner,
    submission: crate::Submission,
    engine: &str,
) -> String {
    let id = submission.id.clone();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission);
    coordinator.handle(&submit, 1).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator.state.jobs[&id].clone();
    let mut expansion = expand(&job, &admission);
    install_engine(&job.tree, engine);
    engines_in_tree(&mut expansion);
    let attempt = job.attempt_id();
    let running = runner
        .start_tla(
            RunRequest {
                id: &attempt,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &admission.cpus,
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            job.expectation.as_ref().unwrap(),
        )
        .unwrap();
    coordinator.observed(&id, Ok(running), false).unwrap();
    follow(coordinator, runner, &id, |job| job.phase == Phase::Ended);
    attempt
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture runs the spec three times and reads the API after each"
)]
fn docker_three_runs_of_a_fixture_spec_flag_the_edited_one_not_comparable() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let host = format!("history-{}", root.file_name().unwrap().to_string_lossy());
    let runner = Runner::new(
        root.join("attempts"),
        RunnerConfig {
            host,
            disk_floor: 0,
            supervisor: supervisor::binary(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut coordinator = open(&root);
    let tiny = include_bytes!("../../../../wrq-runner/tests/fixtures/tla/Tiny.tla");
    let cfg = b"INIT Init\nNEXT Next\nINVARIANT Safe\n";
    let original = model_submission("Tiny", tiny, cfg);
    let edited = model_submission("Tiny", &[&tiny[..], b"\\* edited\n"].concat(), cfg);
    assert_ne!(original.id, edited.id);

    // The first run crashes (an error is not cached), so submitting the same spec again is a new
    // run; the third run is of the spec after an edit.
    let crashed = run_to_the_end(&mut coordinator, &runner, original.clone(), &quick_tlx(1));
    let rerun = run_to_the_end(&mut coordinator, &runner, original.clone(), &quick_tlx(0));
    let changed = run_to_the_end(&mut coordinator, &runner, edited.clone(), &quick_tlx(0));
    assert_eq!(rerun, format!("{}-1", original.id));
    assert_eq!(changed, edited.id);

    let job = &coordinator.state.jobs[&original.id];
    let key = format!(
        "project={}&job={}&configuration={}",
        job.source.project,
        job.name,
        job.tla.as_ref().unwrap().configuration
    );
    let stored = coordinator
        .store
        .runs(&crate::RunKey {
            project: job.source.project.clone(),
            job: job.name.clone(),
            configuration: job.tla.as_ref().unwrap().configuration.clone(),
        })
        .unwrap();
    let hash = |run: &str| {
        stored
            .iter()
            .find(|entry| entry.run == run)
            .unwrap()
            .spec_hash
            .clone()
            .unwrap()
    };
    assert_eq!(hash(&crashed), hash(&rerun));
    assert_ne!(hash(&rerun), hash(&changed));

    let list = format!("/api/v1/history/runs?{key}");
    let paths = vec![
        format!("{list}&spec={}", hash(&crashed)),
        list.clone(),
        format!("{list}&spec={}&comparable=false", hash(&crashed)),
        format!("{list}&complete=false"),
        format!("/api/v1/history/runs/{crashed}/series"),
        format!("/api/v1/history/runs/{rerun}/series"),
        format!("/api/v1/history/runs/{changed}/series"),
    ];
    let answers = crate::http_tests::get_while_serving(&mut coordinator, &root, paths);
    assert!(
        answers.iter().all(|(status, _)| *status == 200),
        "{answers:?}"
    );
    let runs = |answer: &serde_json::Value| -> Vec<(String, String, bool, bool)> {
        answer["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| {
                (
                    run["run"].as_str().unwrap().into(),
                    // A plain outcome serializes as its name, one with a message as `{name: message}`.
                    run["outcome"].as_str().map_or_else(
                        || {
                            run["outcome"]
                                .as_object()
                                .unwrap()
                                .keys()
                                .next()
                                .unwrap()
                                .clone()
                        },
                        str::to_owned,
                    ),
                    run["complete"].as_bool().unwrap(),
                    run["comparable"].as_bool().unwrap(),
                )
            })
            .collect()
    };
    // Compared with the spec as first run, the edited run is the one that is not comparable.
    assert_eq!(
        runs(&answers[0].1),
        [
            (changed.clone(), "Passed".to_owned(), true, false),
            (rerun.clone(), "Passed".to_owned(), true, true),
            (crashed.clone(), "Error".to_owned(), false, true),
        ]
    );
    // Without a given reference the newest run, the edited one, is the reference.
    assert_eq!(
        runs(&answers[1].1)
            .iter()
            .map(|run| run.3)
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    assert_eq!(runs(&answers[2].1).len(), 1);
    assert_eq!(runs(&answers[2].1)[0].0, changed);
    assert_eq!(runs(&answers[3].1)[0].0, crashed);
    // The series come one run at a time: four levels each, ending at the last level's counts.
    for (run, answer) in [&crashed, &rerun, &changed].into_iter().zip(&answers[4..]) {
        assert_eq!(answer.1["run"], *run);
        let levels: Vec<_> = answer.1["series"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|record| record["kind"] == "level")
            .collect();
        assert_eq!(levels.len(), 4, "{run}: {levels:?}");
        assert_eq!(levels[3]["to_depth"], 4);
        assert_eq!(levels[3]["counts"]["distinct"], 20);
    }
}
